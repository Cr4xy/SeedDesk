//! `#![no_std]` 2D Cauchy optical-bench ray tracer and convex fan coalescer.
//!
//! Ported from SeedDesk's optical-bench geometry so the Spectrum theme traces
//! crown-glass dispersion, Snell refraction, total internal reflection, and up
//! to two window-edge mirror bounces entirely inside its sandboxed WebAssembly
//! world module, packing up to 10 coalesced convex spectral fans into `input0`.

/// Maximum intersecting window walls considered on one output.
pub const MAX_WALLS: usize = 24;
/// Maximum traced convex fans packed into `input0` (`10 * 3 = 30 <= 32` loads).
pub const MAX_FANS: usize = 10;
/// Maximum legs traced per ray (incoming + glass + 2 mirror bounces + exit / TIR).
const MAX_STEPS: usize = 7;
/// Uniform spectral samples across 700..400 nm (both ends included) first traced
/// on a bench with few windows, and on one with many.
const INITIAL_RAYS: usize = 33;
const INITIAL_RAYS_CROWDED: usize = 17;
/// Hard ceiling on adaptively subdivided rays.
const MAX_RAYS: usize = 96;
/// Maximum breadth-first adaptive subdivision passes: a window's edge is found
/// to within 300 / 32 / 64 = 0.15 nm on a bench with few windows.
const SUBDIVIDE_ROUNDS: usize = 6;
/// What one trace may spend, in `nearest()` ray-step evaluations weighted by
/// `TRACE_STEP_WEIGHT + walls` (the same weighting the per-step budget uses):
/// 200 evaluations against the full `MAX_WALLS` = 24, and at most
/// `MAX_TRACE_STEP_EVALS` however few walls there are. A worst-case cold
/// `render()` on a dirty 24-wall cabinet so costs what it always did, and a
/// bench with few windows is traced more finely.
const TRACE_STEP_WEIGHT: usize = 4;
const TRACE_WORK: usize = 200 * (TRACE_STEP_WEIGHT + MAX_WALLS);
const MAX_TRACE_STEP_EVALS: usize = 400;
/// The most walls a bench may hold and still start from `INITIAL_RAYS`, whose
/// legs alone then stay within its evaluations.
const UNCROWDED_WALLS: usize = 10;
/// The shortest edge, in logical pixels, a packed spectral fan may have.
const MIN_EDGE_PX: f32 = 0.5;
/// Maximum raw candidate fans collected before selecting the top `MAX_FANS`.
const MAX_CANDIDATES: usize = 48;

const EPS: f64 = 1e-6;
const CENTRE_X: f64 = 0.28;
const CENTRE_Y: f64 = 0.36;
const HEIGHT_FRAC: f64 = 0.32;
/// `tan(30 deg)` for the 60-degree isosceles crown-glass prism.
const TAN_30: f64 = 0.577_350_269_189_625_7;
/// `cos(25 deg)` and `sin(25 deg)` for the incoming collimated white beam.
const COS_25: f64 = 0.906_307_787_036_649_9;
const SIN_25: f64 = 0.422_618_261_740_699_44;
/// `((700 / 400)^2 - 1)` denominator for two-term Cauchy dispersion.
const INV_CAUCHY_DENOM: f64 = 1.0 / ((700.0 / 400.0) * (700.0 / 400.0) - 1.0);
const RED_INDEX: f64 = 1.470;
const DISPERSION: f64 = 0.160;
const MAX_BOUNCES: u8 = 2;

/// Minimum window wall dimension (logical px) accepted by the tracer, rejecting
/// subnormal and sliver windows `< 1 px`.
const MIN_WALL_EXTENT: f32 = 1.0;

pub const FACE_EDGE: u8 = 0;
pub const FACE_GLASS: u8 = 1;
pub const FACE_MIRROR: u8 = 2;

/// Flag values stored in row 2 `.w` of the `10x3 RGBA32F` fan data texture.
pub const FLAG_SPECTRAL: f32 = 0.0;
pub const FLAG_SPECTRAL_MIRROR_RIM: f32 = 1.0;
pub const FLAG_WHITE_BEAM: f32 = 2.0;
pub const FLAG_WHITE_BEAM_FLARE: f32 = 3.0;

#[derive(Clone, Copy, PartialEq)]
pub struct Wall {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Wall {
    pub const ZERO: Self = Self {
        x0: 0.0,
        y0: 0.0,
        x1: 0.0,
        y1: 0.0,
    };
}

#[derive(Clone, Copy)]
struct WallF64 {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

impl WallF64 {
    const ZERO: Self = Self {
        x0: 0.0,
        y0: 0.0,
        x1: 0.0,
        y1: 0.0,
    };
}

/// One packed convex ray fan (or blocked white-beam segment) ready for upload
/// to `input0` (3 texels per fan column).
#[derive(Clone, Copy)]
pub struct PackedFan {
    pub p0: [f32; 2],
    pub p1: [f32; 2],
    pub q0: [f32; 2],
    pub q1: [f32; 2],
    pub lam_lo: f32,
    pub lam_hi: f32,
    pub energy: f32,
    pub flags: f32,
}

impl PackedFan {
    pub const ZERO: Self = Self {
        p0: [0.0; 2],
        p1: [0.0; 2],
        q0: [0.0; 2],
        q1: [0.0; 2],
        lam_lo: 0.0,
        lam_hi: 0.0,
        energy: 0.0,
        flags: 0.0,
    };
}

/// Cached trace output for one display cabinet.
#[derive(Clone, Copy)]
pub struct TracedFans {
    pub fans: [PackedFan; MAX_FANS],
    pub count: usize,
    pub white_blocked: bool,
}

impl TracedFans {
    pub const EMPTY: Self = Self {
        fans: [PackedFan::ZERO; MAX_FANS],
        count: 0,
        white_blocked: false,
    };
}

#[derive(Clone, Copy)]
struct V(f64, f64);

impl V {
    #[inline]
    fn add(self, o: Self) -> Self {
        Self(self.0 + o.0, self.1 + o.1)
    }
    #[inline]
    fn sub(self, o: Self) -> Self {
        Self(self.0 - o.0, self.1 - o.1)
    }
    #[inline]
    fn mul(self, s: f64) -> Self {
        Self(self.0 * s, self.1 * s)
    }
    #[inline]
    fn dot(self, o: Self) -> f64 {
        self.0 * o.0 + self.1 * o.1
    }
    #[inline]
    fn cross(self, o: Self) -> f64 {
        -self.1 * o.0 + self.0 * o.1
    }
    #[inline]
    fn reflect(self, n: Self) -> Self {
        self.sub(n.mul(2.0 * self.dot(n)))
    }
    #[inline]
    fn transmit(self, n: Self, ratio: f64) -> Option<Self> {
        let tangent = self.sub(n.mul(self.dot(n))).mul(ratio);
        let sq = 1.0 - tangent.dot(tangent);
        if sq > EPS {
            Some(tangent.add(n.mul(sqrt_f64(sq))))
        } else {
            None
        }
    }
}

/// Full 53-bit IEEE-754 square root for non-negative `f64` in `#![no_std]`.
#[inline]
fn sqrt_f64(value: f64) -> f64 {
    if value <= 0.0 {
        return 0.0;
    }
    let mut g = f64::from_bits((value.to_bits() >> 1) + 0x1ff7_a3be_a91d_9b1b);
    g = 0.5 * (g + value / g);
    g = 0.5 * (g + value / g);
    g = 0.5 * (g + value / g);
    0.5 * (g + value / g)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Face {
    kind: u8,
    a: u8,
    b: u8,
}

impl Face {
    const ZERO: Self = Self {
        kind: 0,
        a: 0,
        b: 0,
    };
}

#[derive(Clone, Copy)]
struct Leg {
    start: [f32; 2],
    end: [f32; 2],
    face: Face,
    inside_glass: bool,
    energy: f32,
}

impl Leg {
    const ZERO: Self = Self {
        start: [0.0; 2],
        end: [0.0; 2],
        face: Face::ZERO,
        inside_glass: false,
        energy: 0.0,
    };
}

#[derive(Clone, Copy)]
struct Ray {
    wavelength: f64,
    legs: [Leg; MAX_STEPS],
    legs_len: u8,
}

impl Ray {
    const ZERO: Self = Self {
        wavelength: 0.0,
        legs: [Leg::ZERO; MAX_STEPS],
        legs_len: 0,
    };
}

#[derive(Clone, Copy)]
struct CandidateFan {
    fan: PackedFan,
    score: f32,
    depth: u8,
}

impl CandidateFan {
    const ZERO: Self = Self {
        fan: PackedFan::ZERO,
        score: 0.0,
        depth: 0,
    };
}

/// All-zero `.bss` scratch buffers reused across traces without heap allocation.
pub struct TraceScratch {
    rays_a: [Ray; MAX_RAYS],
    rays_b: [Ray; MAX_RAYS],
    walls_f64: [WallF64; MAX_WALLS],
    candidates: [CandidateFan; MAX_CANDIDATES],
    cand_count: usize,
}

impl TraceScratch {
    pub const fn new() -> Self {
        Self {
            rays_a: [Ray::ZERO; MAX_RAYS],
            rays_b: [Ray::ZERO; MAX_RAYS],
            walls_f64: [WallF64::ZERO; MAX_WALLS],
            candidates: [CandidateFan::ZERO; MAX_CANDIDATES],
            cand_count: 0,
        }
    }
}

/// Clips session-space window rectangles to one output's local logical frame,
/// rejecting non-finite or sliver (`< 1 px`) windows, sorting deterministically,
/// and capping at `MAX_WALLS` (24).
pub fn collect_walls(
    rects: &[[f32; 4]],
    origin: [f32; 2],
    size: [f32; 2],
    out: &mut [Wall; MAX_WALLS],
) -> usize {
    let mut count = 0usize;
    let ox = origin[0];
    let oy = origin[1];
    let ow = size[0];
    let oh = size[1];
    if !(ox.is_finite() && oy.is_finite() && ow.is_finite() && oh.is_finite())
        || ow < MIN_WALL_EXTENT
        || oh < MIN_WALL_EXTENT
    {
        return 0;
    }
    let or = ox + ow;
    let ob = oy + oh;

    for r in rects {
        let [rx, ry, rw, rh] = *r;
        if !(rx.is_finite() && ry.is_finite() && rw.is_finite() && rh.is_finite()) {
            continue;
        }
        if rw < MIN_WALL_EXTENT || rh < MIN_WALL_EXTENT {
            continue;
        }
        let left = if rx > ox { rx } else { ox };
        let top = if ry > oy { ry } else { oy };
        let right = if rx + rw < or { rx + rw } else { or };
        let bottom = if ry + rh < ob { ry + rh } else { ob };
        let w = right - left;
        let h = bottom - top;
        if w < MIN_WALL_EXTENT || h < MIN_WALL_EXTENT {
            continue;
        }
        let wall = Wall {
            x0: left - ox,
            y0: top - oy,
            x1: right - ox,
            y1: bottom - oy,
        };
        if count < MAX_WALLS {
            out[count] = wall;
            count += 1;
        } else {
            // Keep the 24 largest intersecting windows when more than 24 overlap one output.
            let area = w * h;
            let mut smallest_idx = 0usize;
            let mut smallest_area = (out[0].x1 - out[0].x0) * (out[0].y1 - out[0].y0);
            let mut k = 1usize;
            while k < MAX_WALLS {
                let a = (out[k].x1 - out[k].x0) * (out[k].y1 - out[k].y0);
                if a < smallest_area {
                    smallest_area = a;
                    smallest_idx = k;
                }
                k += 1;
            }
            if area > smallest_area {
                out[smallest_idx] = wall;
            }
        }
    }

    // Insertion sort by `(x0, y0, x1, y1)` so window-list reorderings never re-trace.
    let mut i = 1usize;
    while i < count {
        let key = out[i];
        let mut j = i;
        while j > 0 && wall_gt(out[j - 1], key) {
            out[j] = out[j - 1];
            j -= 1;
        }
        out[j] = key;
        i += 1;
    }
    count
}

#[inline]
fn wall_gt(a: Wall, b: Wall) -> bool {
    if a.x0 != b.x0 {
        return a.x0 > b.x0;
    }
    if a.y0 != b.y0 {
        return a.y0 > b.y0;
    }
    if a.x1 != b.x1 {
        return a.x1 > b.x1;
    }
    a.y1 > b.y1
}

/// Geometry of the optical bench for one output size.
struct BenchGeom {
    size: V,
    prism: [V; 3],
    prism_edges: [V; 3],
    prism_unit_n: [V; 3],
    source: V,
    direction: V,
}

impl BenchGeom {
    fn new(w: f32, h: f32) -> Self {
        let size = V(f64::from(w), f64::from(h));
        let centre = V(size.0 * CENTRE_X, size.1 * CENTRE_Y);
        let min_dim = if size.0 < size.1 { size.0 } else { size.1 };
        let ph = min_dim * HEIGHT_FRAC;
        let pw = ph * TAN_30;
        let prism = [
            V(centre.0 - pw, centre.1 + ph * 0.5),
            V(centre.0, centre.1 - ph * 0.5),
            V(centre.0 + pw, centre.1 + ph * 0.5),
        ];
        let mut prism_edges = [V(0.0, 0.0); 3];
        let mut prism_unit_n = [V(0.0, 0.0); 3];
        let mut i = 0usize;
        while i < 3 {
            let e = prism[(i + 1) % 3].sub(prism[i]);
            let len = sqrt_f64(e.dot(e));
            prism_edges[i] = e;
            prism_unit_n[i] = V(e.1 / len, -e.0 / len);
            i += 1;
        }
        let target = V(
            (prism[0].0 + prism[1].0) * 0.5,
            (prism[0].1 + prism[1].1) * 0.5,
        );
        let direction = V(COS_25, -SIN_25);
        let tx = target.0 / direction.0;
        let ty = (size.1 - target.1) / -direction.1;
        let dist = if tx < ty { tx } else { ty };
        let source = target.sub(direction.mul(dist));
        Self {
            size,
            prism,
            prism_edges,
            prism_unit_n,
            source,
            direction,
        }
    }

    fn nearest(&self, p: V, d: V, walls: &[WallF64]) -> Option<(f64, V, Face)> {
        let mut best_t = f64::INFINITY;
        let mut best_n = V(0.0, 0.0);
        let mut best_face = Face::ZERO;

        let has_dx = d.0.abs() > EPS;
        let has_dy = d.1.abs() > EPS;
        let inv_dx = if has_dx { 1.0 / d.0 } else { 0.0 };
        let inv_dy = if has_dy { 1.0 / d.1 } else { 0.0 };

        // 1. Output borders.
        if has_dx {
            let far = d.0 > 0.0;
            let bound = if far { self.size.0 } else { 0.0 };
            let t = (bound - p.0) * inv_dx;
            if t > EPS && t < best_t - EPS {
                best_t = t;
                best_n = V(0.0, 0.0);
                best_face = Face {
                    kind: FACE_EDGE,
                    a: u8::from(far),
                    b: 0,
                };
            }
        }
        if has_dy {
            let far = d.1 > 0.0;
            let bound = if far { self.size.1 } else { 0.0 };
            let t = (bound - p.1) * inv_dy;
            if t > EPS && t < best_t - EPS {
                best_t = t;
                best_n = V(0.0, 0.0);
                best_face = Face {
                    kind: FACE_EDGE,
                    a: 2 + u8::from(far),
                    b: 0,
                };
            }
        }

        // 2. Window mirror walls (checked before glass on exact ties, with fast
        //    half-space culling so walls behind the ray cost 2 comparisons).
        let qx = p.0 + d.0 * (2.0 * EPS);
        let qy = p.1 + d.1 * (2.0 * EPS);
        let dx_pos = d.0 > 0.0;
        let dy_pos = d.1 > 0.0;
        let mut idx = 0usize;
        while idx < walls.len() {
            let w = walls[idx];
            if qx >= w.x0 && qx <= w.x1 && qy >= w.y0 && qy <= w.y1 {
                return None;
            }
            if (dx_pos && w.x1 < p.0)
                || (!dx_pos && has_dx && w.x0 > p.0)
                || (dy_pos && w.y1 < p.1)
                || (!dy_pos && has_dy && w.y0 > p.1)
            {
                idx += 1;
                continue;
            }
            if has_dx {
                let target_x = if dx_pos { w.x0 } else { w.x1 };
                let t = (target_x - p.0) * inv_dx;
                if t > EPS && t < best_t - EPS {
                    let y = p.1 + d.1 * t;
                    if y >= w.y0 - EPS && y <= w.y1 + EPS {
                        best_t = t;
                        best_n = V(1.0, 0.0);
                        best_face = Face {
                            kind: FACE_MIRROR,
                            a: idx as u8,
                            b: 0,
                        };
                    }
                }
            }
            if has_dy {
                let target_y = if dy_pos { w.y0 } else { w.y1 };
                let t = (target_y - p.1) * inv_dy;
                if t > EPS && t < best_t - EPS {
                    let x = p.0 + d.0 * t;
                    if x >= w.x0 - EPS && x <= w.x1 + EPS {
                        best_t = t;
                        best_n = V(0.0, 1.0);
                        best_face = Face {
                            kind: FACE_MIRROR,
                            a: idx as u8,
                            b: 1,
                        };
                    }
                }
            }
            idx += 1;
        }

        // 3. Crown-glass prism faces.
        let mut gi = 0usize;
        while gi < 3 {
            let a = self.prism[gi];
            let edge = self.prism_edges[gi];
            let det = d.cross(edge);
            if det.abs() > EPS {
                let ap = a.sub(p);
                let inv_det = 1.0 / det;
                let u = ap.cross(d) * inv_det;
                if u >= -EPS && u <= 1.0 + EPS {
                    let t = ap.cross(edge) * inv_det;
                    if t > EPS && t < best_t - EPS {
                        let sgn = if det >= 0.0 { 1.0 } else { -1.0 };
                        best_t = t;
                        best_n = self.prism_unit_n[gi].mul(sgn);
                        best_face = Face {
                            kind: FACE_GLASS,
                            a: gi as u8,
                            b: 0,
                        };
                    }
                }
            }
            gi += 1;
        }

        if best_t.is_finite() {
            Some((best_t, best_n, best_face))
        } else {
            None
        }
    }

    fn trace_ray(&self, wavelength: f64, walls: &[WallF64], step_evals: &mut usize) -> Ray {
        let r = 700.0 / wavelength;
        let fraction = (r * r - 1.0) * INV_CAUCHY_DENOM;
        let index = RED_INDEX + fraction * DISPERSION;
        let inv_index = 1.0 / index;

        let mut start = self.source;
        let mut d = self.direction;
        let mut inside = false;
        let mut energy = 1.0_f32;
        let mut mirrors = 0u8;
        let mut out = Ray {
            wavelength,
            legs: [Leg::ZERO; MAX_STEPS],
            legs_len: 0,
        };

        let mut step = 0usize;
        while step < MAX_STEPS {
            *step_evals += 1;
            let Some((dist, normal, face)) = self.nearest(start, d, walls) else {
                break;
            };
            let end = start.add(d.mul(dist));
            out.legs[step] = Leg {
                start: [start.0 as f32, start.1 as f32],
                end: [end.0 as f32, end.1 as f32],
                face,
                inside_glass: inside,
                energy,
            };
            out.legs_len = (step + 1) as u8;
            start = end;

            match face.kind {
                FACE_EDGE => break,
                FACE_MIRROR => {
                    if mirrors >= MAX_BOUNCES {
                        break;
                    }
                    mirrors += 1;
                    d = d.reflect(normal);
                    energy *= 0.76;
                }
                _ => {
                    let ratio = if inside { index } else { inv_index };
                    if let Some(refracted) = d.transmit(normal, ratio) {
                        inside = !inside;
                        d = refracted;
                        energy *= 0.96;
                    } else {
                        d = d.reflect(normal);
                        energy *= 0.92;
                    }
                }
            }
            step += 1;
        }

        out
    }
}

/// Checks whether any wall corner sits strictly between two adjacent rays' legs.
fn narrow_obstacle(a: &Leg, b: &Leg, walls: &[WallF64]) -> bool {
    if walls.is_empty() || (a.end[0] == b.end[0] && a.end[1] == b.end[1]) {
        return false;
    }
    let min_x = f64::from(min4(a.start[0], a.end[0], b.start[0], b.end[0]));
    let max_x = f64::from(max4(a.start[0], a.end[0], b.start[0], b.end[0]));
    let min_y = f64::from(min4(a.start[1], a.end[1], b.start[1], b.end[1]));
    let max_y = f64::from(max4(a.start[1], a.end[1], b.start[1], b.end[1]));

    let a0 = V(f64::from(a.start[0]), f64::from(a.start[1]));
    let b0 = V(f64::from(b.start[0]), f64::from(b.start[1]));
    let da = V(f64::from(a.end[0]), f64::from(a.end[1])).sub(a0);
    let db = V(f64::from(b.end[0]), f64::from(b.end[1])).sub(b0);
    let da2 = da.dot(da);
    let db2 = db.dot(db);

    let mut i = 0usize;
    while i < walls.len() {
        let w = walls[i];
        if w.x1 >= min_x && w.x0 <= max_x && w.y1 >= min_y && w.y0 <= max_y {
            let xs = [w.x0, w.x1];
            let ys = [w.y0, w.y1];
            let mut xi = 0usize;
            while xi < 2 {
                let mut yi = 0usize;
                while yi < 2 {
                    let q = V(xs[xi], ys[yi]);
                    let qa = q.sub(a0);
                    let qb = q.sub(b0);
                    let s = da.dot(qa);
                    let t = db.dot(qb);
                    if s > EPS
                        && s < da2 - EPS
                        && t > EPS
                        && t < db2 - EPS
                        && da.cross(qa) * db.cross(qb) < -EPS
                    {
                        return true;
                    }
                    yi += 1;
                }
                xi += 1;
            }
        }
        i += 1;
    }
    false
}

#[inline]
fn min4(a: f32, b: f32, c: f32, d: f32) -> f32 {
    let ab = if a < b { a } else { b };
    let cd = if c < d { c } else { d };
    if ab < cd {
        ab
    } else {
        cd
    }
}

#[inline]
fn max4(a: f32, b: f32, c: f32, d: f32) -> f32 {
    let ab = if a > b { a } else { b };
    let cd = if c > d { c } else { d };
    if ab > cd {
        ab
    } else {
        cd
    }
}

fn rays_need_split(a: &Ray, b: &Ray, walls: &[WallF64], check_narrow: bool) -> bool {
    if a.legs_len != b.legs_len {
        return true;
    }
    let len = a.legs_len as usize;
    let mut k = 0usize;
    while k < len {
        if a.legs[k].face != b.legs[k].face {
            return true;
        }
        if check_narrow && !a.legs[k].inside_glass && narrow_obstacle(&a.legs[k], &b.legs[k], walls)
        {
            return true;
        }
        k += 1;
    }
    false
}

fn same_path_up_to(a: &Ray, b: &Ray, depth: usize) -> bool {
    if (a.legs_len as usize) <= depth || (b.legs_len as usize) <= depth {
        return false;
    }
    let mut k = 0usize;
    while k <= depth {
        if a.legs[k].face != b.legs[k].face || a.legs[k].inside_glass != b.legs[k].inside_glass {
            return false;
        }
        k += 1;
    }
    true
}

fn same_prefix_before(a: &Ray, b: &Ray, depth: usize) -> bool {
    if (a.legs_len as usize) <= depth || (b.legs_len as usize) <= depth {
        return false;
    }
    let mut k = 0usize;
    while k < depth {
        if a.legs[k].face != b.legs[k].face || a.legs[k].inside_glass != b.legs[k].inside_glass {
            return false;
        }
        k += 1;
    }
    true
}

#[inline]
fn screen_corner(edge_a: u8, edge_b: u8, w: f32, h: f32) -> Option<[f32; 2]> {
    let a_horiz = edge_a <= 1;
    let b_horiz = edge_b <= 1;
    if a_horiz == b_horiz {
        return None;
    }
    let x_edge = if a_horiz { edge_a } else { edge_b };
    let y_edge = if a_horiz { edge_b } else { edge_a };
    let x = if x_edge == 1 { w } else { 0.0 };
    let y = if y_edge == 3 { h } else { 0.0 };
    Some([x, y])
}

#[inline]
fn cross2(a: [f32; 2], b: [f32; 2]) -> f32 {
    a[0] * b[1] - a[1] * b[0]
}

/// Traces the optical bench for `(width, height)` against `walls` and packs up
/// to `MAX_FANS` (10) highest-energy / widest convex spectral fans, respecting
/// `MAX_TRACE_STEP_EVALS` so even a worst-case 24-wall cold render stays bounded.
pub fn trace_and_pack(
    width: f32,
    height: f32,
    walls: &[Wall],
    scratch: &mut TraceScratch,
) -> TracedFans {
    let geom = BenchGeom::new(width, height);
    let mut out = TracedFans::EMPTY;

    let wall_len = walls.len().min(MAX_WALLS);
    let mut wi = 0usize;
    while wi < wall_len {
        let w = walls[wi];
        scratch.walls_f64[wi] = WallF64 {
            x0: f64::from(w.x0),
            y0: f64::from(w.y0),
            x1: f64::from(w.x1),
            y1: f64::from(w.y1),
        };
        wi += 1;
    }
    let walls_f64 = &scratch.walls_f64[..wall_len];
    let mut step_evals = 0usize;
    let eval_cap = (TRACE_WORK / (TRACE_STEP_WEIGHT + wall_len)).min(MAX_TRACE_STEP_EVALS);
    let initial = if wall_len <= UNCROWDED_WALLS {
        INITIAL_RAYS
    } else {
        INITIAL_RAYS_CROWDED
    };

    // 1. Initial uniform sweep across 700..400 nm.
    let mut i = 0usize;
    while i < initial {
        let lam = 700.0 - 300.0 * (i as f64) / ((initial - 1) as f64);
        scratch.rays_a[i] = geom.trace_ray(lam, walls_f64, &mut step_evals);
        i += 1;
    }
    let mut ray_count = initial;
    let mut src_is_a = true;

    // 2. Bounded breadth-first adaptive subdivision along face discontinuities,
    //    double-buffered between `rays_a` and `rays_b` with zero extra copies.
    let mut round = 0usize;
    while round < SUBDIVIDE_ROUNDS && ray_count < MAX_RAYS && step_evals < eval_cap {
        let check_narrow = round == 0 && wall_len > 0;
        let (src, dst) = if src_is_a {
            (&scratch.rays_a[..ray_count], &mut scratch.rays_b)
        } else {
            (&scratch.rays_b[..ray_count], &mut scratch.rays_a)
        };
        let mut new_count = 0usize;
        let mut added = false;

        let mut r = 0usize;
        while r < ray_count {
            let cur = src[r];
            if new_count < MAX_RAYS {
                dst[new_count] = cur;
                new_count += 1;
            }
            if r + 1 < ray_count && step_evals < eval_cap {
                let nxt = src[r + 1];
                let remaining_orig = ray_count - (r + 1);
                if new_count + remaining_orig < MAX_RAYS
                    && rays_need_split(&cur, &nxt, walls_f64, check_narrow)
                {
                    let mid_lam = 0.5 * (cur.wavelength + nxt.wavelength);
                    dst[new_count] = geom.trace_ray(mid_lam, walls_f64, &mut step_evals);
                    new_count += 1;
                    added = true;
                }
            }
            r += 1;
        }

        if !added {
            break;
        }
        ray_count = new_count;
        src_is_a = !src_is_a;
        round += 1;
    }

    let rays = if src_is_a {
        &scratch.rays_a[..ray_count]
    } else {
        &scratch.rays_b[..ray_count]
    };

    if ray_count == 0 {
        out.white_blocked = true;
        return out;
    }

    // Closed shutter: source sits inside a window wall.
    let mut r = 0usize;
    while r < ray_count {
        if rays[r].legs_len == 0 {
            out.white_blocked = true;
            return out;
        }
        r += 1;
    }

    // Determine shared leading white legs between the outermost rays.
    let first = rays[0];
    let last = rays[ray_count - 1];
    let min_fl = if first.legs_len < last.legs_len {
        first.legs_len as usize
    } else {
        last.legs_len as usize
    };
    let mut white_legs = 0usize;
    while white_legs < min_fl {
        let a = first.legs[white_legs];
        let b = last.legs[white_legs];
        if a.face == b.face
            && (a.start[0] - b.start[0]).abs() < 1e-3
            && (a.start[1] - b.start[1]).abs() < 1e-3
            && (a.end[0] - b.end[0]).abs() < 1e-3
            && (a.end[1] - b.end[1]).abs() < 1e-3
        {
            white_legs += 1;
        } else {
            break;
        }
    }

    let unblocked_prism = white_legs == 1
        && first.legs[0].face
            == (Face {
                kind: FACE_GLASS,
                a: 0,
                b: 0,
            })
        && first.legs_len >= 2
        && first.legs[1].inside_glass;

    scratch.cand_count = 0;

    if !unblocked_prism {
        out.white_blocked = true;
        let mut w_idx = 0usize;
        while w_idx < white_legs && scratch.cand_count < MAX_CANDIDATES {
            let leg = first.legs[w_idx];
            let has_flare = leg.face.kind == FACE_MIRROR || leg.face.kind == FACE_GLASS;
            scratch.candidates[scratch.cand_count] = CandidateFan {
                fan: PackedFan {
                    p0: leg.start,
                    p1: leg.end,
                    q0: leg.start,
                    q1: leg.end,
                    lam_lo: 550.0,
                    lam_hi: 550.0,
                    energy: leg.energy,
                    flags: if has_flare {
                        FLAG_WHITE_BEAM_FLARE
                    } else {
                        FLAG_WHITE_BEAM
                    },
                },
                score: 1.0e6 * leg.energy,
                depth: w_idx as u8,
            };
            scratch.cand_count += 1;
            w_idx += 1;
        }
    }

    // 3. Coalesce contiguous same-reflection-path rays into convex spectral fans.
    let mut max_depth = 0usize;
    r = 0;
    while r < ray_count {
        let l = rays[r].legs_len as usize;
        if l > max_depth {
            max_depth = l;
        }
        r += 1;
    }

    let start_depth = if white_legs < MAX_STEPS {
        white_legs
    } else {
        MAX_STEPS
    };
    let mut depth = start_depth;
    while depth < max_depth {
        let mut run_lo = 0usize;
        while run_lo < ray_count {
            let ray_lo = rays[run_lo];
            if (ray_lo.legs_len as usize) <= depth {
                run_lo += 1;
                continue;
            }
            let mut run_hi = run_lo;
            while run_hi + 1 < ray_count && same_path_up_to(&rays[run_lo], &rays[run_hi + 1], depth)
            {
                run_hi += 1;
            }

            if run_hi > run_lo && scratch.cand_count < MAX_CANDIDATES {
                let leg_lo = rays[run_lo].legs[depth];
                let leg_hi = rays[run_hi].legs[depth];
                let mut p0 = leg_lo.start;
                let mut p1 = leg_lo.end;
                let mut q0 = leg_hi.start;
                let mut q1 = leg_hi.end;
                let mut lam_lo = rays[run_lo].wavelength as f32;
                let mut lam_hi = rays[run_hi].wavelength as f32;

                // Seal screen-corner split seams seamlessly when adjacent edge-hitting
                // runs meet at a display corner (e.g. right edge + bottom edge).
                if leg_lo.face.kind == FACE_EDGE {
                    if run_lo > 0 {
                        let prev = &rays[run_lo - 1];
                        if same_prefix_before(prev, &rays[run_lo], depth)
                            && prev.legs[depth].face.kind == FACE_EDGE
                        {
                            if let Some(corner) =
                                screen_corner(prev.legs[depth].face.a, leg_lo.face.a, width, height)
                            {
                                p1 = corner;
                                p0 = [
                                    0.5 * (prev.legs[depth].start[0] + p0[0]),
                                    0.5 * (prev.legs[depth].start[1] + p0[1]),
                                ];
                                lam_lo = 0.5 * (prev.wavelength as f32 + lam_lo);
                            }
                        }
                    }
                    if run_hi + 1 < ray_count {
                        let next = &rays[run_hi + 1];
                        if same_prefix_before(&rays[run_hi], next, depth)
                            && next.legs[depth].face.kind == FACE_EDGE
                        {
                            if let Some(corner) =
                                screen_corner(leg_hi.face.a, next.legs[depth].face.a, width, height)
                            {
                                q1 = corner;
                                q0 = [
                                    0.5 * (q0[0] + next.legs[depth].start[0]),
                                    0.5 * (q0[1] + next.legs[depth].start[1]),
                                ];
                                lam_hi = 0.5 * (lam_hi + next.wavelength as f32);
                            }
                        }
                    }
                }

                // Canonicalize winding so `(p0 -> p1 -> q1 -> q0)` is always CW in y-down
                // screen coordinates (`signed_area > 0`), keeping each edge's exact wavelength.
                let signed_area2 = cross2(
                    [p1[0] - p0[0], p1[1] - p0[1]],
                    [q1[0] - p0[0], q1[1] - p0[1]],
                ) + cross2(
                    [q1[0] - p0[0], q1[1] - p0[1]],
                    [q0[0] - p0[0], q0[1] - p0[1]],
                );
                let area = 0.5 * signed_area2.abs();
                // The material divides by the length of each edge, and of a rim's end.
                let long = |a: [f32; 2], b: [f32; 2]| {
                    let d = [b[0] - a[0], b[1] - a[1]];
                    d[0] * d[0] + d[1] * d[1] >= MIN_EDGE_PX * MIN_EDGE_PX
                };
                if area >= 1.0 && long(p0, p1) && long(q0, q1) {
                    if signed_area2 < 0.0 {
                        let tmp_p0 = p0;
                        let tmp_p1 = p1;
                        let tmp_lam = lam_lo;
                        p0 = q0;
                        p1 = q1;
                        lam_lo = lam_hi;
                        q0 = tmp_p0;
                        q1 = tmp_p1;
                        lam_hi = tmp_lam;
                    }
                    let energy = 0.5 * (leg_lo.energy + leg_hi.energy);
                    let lam_span = (lam_lo - lam_hi).abs();
                    let flags = if leg_lo.face.kind == FACE_MIRROR && long(p1, q1) {
                        FLAG_SPECTRAL_MIRROR_RIM
                    } else {
                        FLAG_SPECTRAL
                    };
                    let sqrt_area = sqrt_f64(f64::from(area)) as f32;
                    let score = energy * (sqrt_area + lam_span * 2.5);
                    scratch.candidates[scratch.cand_count] = CandidateFan {
                        fan: PackedFan {
                            p0,
                            p1,
                            q0,
                            q1,
                            lam_lo,
                            lam_hi,
                            energy,
                            flags,
                        },
                        score,
                        depth: depth as u8,
                    };
                    scratch.cand_count += 1;
                }
            }

            run_lo = run_hi + 1;
        }
        depth += 1;
    }

    // 4. Select up to `MAX_FANS` highest-scoring fans, then sort by ascending depth.
    let cand_count = scratch.cand_count;
    let take = if cand_count < MAX_FANS {
        cand_count
    } else {
        MAX_FANS
    };

    let mut s = 0usize;
    while s < take {
        let mut best = s;
        let mut j = s + 1;
        while j < cand_count {
            if scratch.candidates[j].score > scratch.candidates[best].score {
                best = j;
            }
            j += 1;
        }
        if best != s {
            let tmp = scratch.candidates[s];
            scratch.candidates[s] = scratch.candidates[best];
            scratch.candidates[best] = tmp;
        }
        s += 1;
    }

    let mut a = 1usize;
    while a < take {
        let key = scratch.candidates[a];
        let mut b = a;
        while b > 0 && scratch.candidates[b - 1].depth > key.depth {
            scratch.candidates[b] = scratch.candidates[b - 1];
            b -= 1;
        }
        scratch.candidates[b] = key;
        a += 1;
    }

    let mut k = 0usize;
    while k < take {
        out.fans[k] = scratch.candidates[k].fan;
        k += 1;
    }
    out.count = take;
    out
}
