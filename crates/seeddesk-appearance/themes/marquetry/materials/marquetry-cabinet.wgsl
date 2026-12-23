
struct MaterialPass {
    params: array<vec4<f32>, 4>,
    target_size: vec4<f32>,
    rect: vec4<f32>,
    time: vec4<f32>,
    pointer: vec4<f32>,
    input0_size: vec4<f32>,
    input1_size: vec4<f32>,
    env: vec4<f32>,
    base_color: vec4<f32>,
    window_rect: vec4<f32>,
    window_size: vec4<f32>,
}

@group(0) @binding(0) var<uniform> mp: MaterialPass;
@group(1) @binding(0) var input0: texture_2d<f32>;
@group(1) @binding(1) var input1: texture_2d<f32>;

struct MaterialVertex {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> MaterialVertex {
    let corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
    );
    let corner = corners[index % 6u];
    let point = mix(mp.rect.xy, mp.rect.zw, corner);
    let size = max(mp.target_size.xy, vec2<f32>(1.0));
    var out: MaterialVertex;
    out.position = vec4<f32>(point.x / size.x * 2.0 - 1.0, 1.0 - point.y / size.y * 2.0, 0.0, 1.0);
    out.uv = corner;
    return out;
}

fn load_input0(p: vec2<f32>) -> vec4<f32> {
    let size = vec2<i32>(mp.input0_size.xy);
    if mp.input0_size.z < 0.5 || any(size < vec2<i32>(1)) {
        return vec4<f32>(0.0);
    }
    return textureLoad(input0, clamp(vec2<i32>(floor(p)), vec2<i32>(0), size - vec2<i32>(1)), 0);
}

fn load_input1(p: vec2<f32>) -> vec4<f32> {
    let size = vec2<i32>(mp.input1_size.xy);
    if mp.input1_size.z < 0.5 || any(size < vec2<i32>(1)) {
        return vec4<f32>(0.0);
    }
    return textureLoad(input1, clamp(vec2<i32>(floor(p)), vec2<i32>(0), size - vec2<i32>(1)), 0);
}

// Marquetry's cabinet, shaded for every device pixel: a walnut and ebony
// recess inside a brass-strung apron, two-cell veneers with curved growth
// rings meeting straight fibres at a mitre, a bevelled brass edge, an inlaid
// compass and three countersunk rivets, and turned brass bezels holding nacre
// cabochons in the cells no veneer covers. The veneer in flight is turned
// here too, and the pale and gold threads of the rest of the repair lie over
// everything.
//
// The world module hands the board over in `input0`, one row per display:
// texels 0..192 one per grid cell, `[kind, tone, threads, 0]`, then
// `[left, top, pitch, columns]` and `[rows, veneer height, flight, pin]`, in
// that display's logical pixels.
//   kind:    0 bare, 1 stud, 2..5 one end of a veneer whose other end lies
//            to the right, left, below or above.
//   tone:    0 walnut, 1 cherry, 2 maple.
//   threads: two bits a direction (right, left, down, up), 1 gold, 2 pearl.
//   flight:  mode (0 none, 1 slide, 2 pivot, 3 drop) + 4 * tone + 16 *
//            direction from the pin to the gap + 64 * direction from the pin
//            to the end it frees, directions 0 right, 1 left, 2 down, 3 up.
//   pin:     the cell the veneer in flight turns or slides through.
//
// mp.params[0]: display row + 1 (0 on the desktop's own pass, which draws the
//               bare recess), eased flight 0..1, logical width and height.

const INK: vec3<f32> = vec3<f32>(0.168627, 0.082353, 0.074510);
const DARK: vec3<f32> = vec3<f32>(0.403922, 0.207843, 0.152941);
const WOOD: vec3<f32> = vec3<f32>(0.650980, 0.333333, 0.192157);
const HONEY: vec3<f32> = vec3<f32>(0.776471, 0.537255, 0.313725);
const BRASS: vec3<f32> = vec3<f32>(0.945098, 0.725490, 0.333333);
const PEARL: vec3<f32> = vec3<f32>(0.843137, 1.0, 0.964706);
const CELLS: f32 = 192.0;
/// The engraving's own resolution across a veneer's height.
const STAMP: f32 = 112.0;
const TAU: f32 = 6.2831853;
const HALF_PI: f32 = 1.5707963;

// A fixed-shift integer hash: the same bits on every tier.
fn fleck(x: u32, y: u32) -> f32 {
    var n = x + y * 719u;
    n = (n ^ (n >> 9u)) * 0x9e3779b9u;
    return f32((n ^ (n >> 11u)) & 255u) * (1.0 / 255.0);
}

// Brass by burnish: dark to brass, then on towards a pearly glint.
fn gold(t: f32) -> vec3<f32> {
    let k = clamp(t * 44.0, 0.0, 63.0);
    return select(mix(BRASS, PEARL, (k - 44.0) / 25.0), mix(DARK, BRASS, k / 44.0), k <= 44.0);
}

// 0 right, 1 left, 2 down, 3 up.
fn direction(code: u32) -> vec2<f32> {
    let s = select(1.0, -1.0, (code & 1u) != 0u);
    return select(vec2<f32>(s, 0.0), vec2<f32>(0.0, s), code >= 2u);
}

// A thread eight pixels across, brightest along its middle.
fn thread_alpha(dist: f32) -> f32 {
    return select(0.0, exp2(-0.84 * max(dist - 0.5, 0.0)), dist < 4.0);
}

// The cabinet itself: a recess of ink and dark walnut, and outside the grid
// an apron of wood with a brass string seven pixels out. `uv` runs over the
// display, `edge` is how far inside the grid the pixel lies.
fn ground(uv: vec2<f32>, edge: f32, plain: bool) -> vec3<f32> {
    // The grain of a 160 by 112 wash, read between its texels; the mean
    // alone where only the ground is asked for.
    var grain = 0.1;
    if !plain {
        let g = max(uv * vec2<f32>(160.0, 112.0) - 0.5, vec2<f32>(0.0));
        let c = floor(g);
        let f = g - c;
        let i0 = min(u32(c.x), 159u);
        let j0 = min(u32(c.y), 111u);
        let i1 = min(i0 + 1u, 159u);
        let j1 = min(j0 + 1u, 111u);
        let streak = mix(
            mix(fleck(i0 / 20u, j0), fleck(i1 / 20u, j0), f.x),
            mix(fleck(i0 / 20u, j1), fleck(i1 / 20u, j1), f.x),
            f.y,
        );
        let fine = mix(mix(fleck(i0, j0), fleck(i1, j0), f.x), mix(fleck(i0, j1), fleck(i1, j1), f.x), f.y);
        grain = streak * 0.14 + fine * 0.06;
    }
    let s = 3.0 * uv.x + 1.7 * uv.y - 1.35;
    let sheen = 1.0 / (1.0 + s * s);
    var c = mix(INK, DARK, clamp(grain + 0.24 * sheen, 0.0, 1.0));
    if edge < 0.0 {
        c = mix(c, WOOD, clamp(grain + sheen * 0.18, 0.0, 1.0));
        c = mix(c, BRASS, max(1.0 - abs(edge + 7.0) / 4.0, 0.0) * (0.35 + 0.38 * sheen));
    }
    return c;
}

// One veneer, lying lengthwise: `q.x` runs -1..1 end to end, `q.y` -0.5..0.5
// side to side. Growth rings curve in from each end up to the mitre, straight
// fibres run on past it, pores follow the rings and the light falls from the
// upper left.
fn veneer(q: vec2<f32>, tone: f32) -> vec3<f32> {
    let x = q.x;
    let y = q.y;
    let u = abs(x);
    let v = abs(y);
    let end = 1.0 - u;
    let edge = min(min(end, 0.5 - v), (end + 0.5 - v - 0.065) * 0.70710678);
    let sheen = clamp(0.54 - 0.22 * x - 0.45 * y, 0.0, 1.0);
    let glint = max(1.0 - abs(x + 0.31 + y * 0.43) * 3.2, 0.0);
    let brass = 0.16 + 0.79 * sheen + glint * 0.28;
    // The bevelled brass edge between two ebony lines, lit on its upper and
    // left sides.
    if edge < 0.052 {
        if edge < 0.012 || edge > 0.036 {
            return INK;
        }
        let lit = select(y, x, end < 0.5 - v);
        return select(DARK, gold(brass), lit < 0.0);
    }
    // Countersunk brass at the centre and both shoulders.
    let r = min(abs(end - 0.246), u);
    let d = r * r + v * v;
    if d < 0.059 * 0.059 {
        return select(gold(brass + 0.28 - 6.0 * y), INK, d > 0.045 * 0.045);
    }
    // The compass, its points split light and dark.
    let a = min(u * 0.61 + v, u + v * 0.48);
    if a < 0.313 {
        if a > 0.292 {
            return INK;
        }
        if a > 0.272 {
            return gold(brass + 0.3);
        }
        if a > 0.227 {
            return DARK;
        }
        if (x * y > 0.0) != (u > v) {
            return gold(0.46 + sheen * 0.54);
        }
        return mix(DARK, HONEY, sheen);
    }
    // The mitre cuts the straight fibres across the growth rings.
    let seam = end - 0.136 - 0.12 * v;
    if abs(seam) < 0.009 || abs(v - 0.409) < 0.009 {
        return gold(brass * 0.66);
    }
    var ring = y * 18.0 + sin(x * 4.6 + y * 7.0) * 0.49 + sin(x * 2.4) * 0.7;
    if seam < 0.0 {
        let e = end + 0.17;
        let w = y + 0.12;
        ring = sqrt(w * w * 0.74 + e * e) * 25.0;
    }
    let ripple = sin(ring * TAU);
    let i = u32(max((x + 1.0) * STAMP, 0.0));
    let j = u32(max((y + 0.5) * STAMP, 0.0));
    let pore = fleck(i / 14u, u32(max(ring * 8.0 + 256.0, 0.0)));
    let noise = fleck(i, j);
    var t = 0.11 + 0.48 * sheen + 0.17 * glint + 0.16 * pore + 0.09 * noise + 0.072 * ripple;
    if seam < 0.0 {
        t *= 0.66;
    }
    if ripple > 0.87 {
        t -= 0.1;
    }
    let base = select(select(WOOD, DARK, tone < 1.5), INK, tone < 0.5);
    let face = select(select(BRASS, HONEY, tone < 1.5), WOOD, tone < 0.5);
    return mix(base, face, clamp(t, 0.0, 1.0));
}

// A turned bezel with a nacre cabochon in a square of walnut, `q` running
// -0.5..0.5 each way over a square `side` logical pixels across. The
// highlight crosses the growth bands rather than following them.
fn stud(q: vec2<f32>, side: f32) -> vec3<f32> {
    let x = q.x;
    let y = q.y;
    if max(abs(x), abs(y)) > 0.474 {
        return INK;
    }
    let d = length(q);
    let light = clamp(0.52 - x - y, 0.0, 1.0);
    let flicker = sin(x * 17.0 + y * 45.0 + sin(x * 24.0 + y * 8.0) * 1.7);
    let rim = mix(DARK, BRASS, clamp(light + 0.2, 0.0, 1.0));
    let i = u32(max((x + 0.5) * side, 0.0));
    let j = u32(max((y + 0.5) * side, 0.0));
    var c = mix(INK, DARK, clamp(light * 0.55 + fleck(i / 25u, j) * 0.29, 0.0, 1.0));
    if d < 0.235 {
        let shell = mix(PEARL, mix(WOOD, PEARL, 0.53), clamp(0.37 + 0.36 * flicker, 0.0, 1.0));
        c = mix(INK, shell, clamp(1.08 + light * 0.47 - d * 2.6, 0.0, 1.0));
        c = mix(c, PEARL, clamp(1.3 - 11.0 * length(q + vec2<f32>(0.074, 0.092)), 0.0, 1.0));
    } else if d < 0.248 {
        c = INK;
    } else if d < 0.295 || abs(d - 0.34) < 0.008 {
        c = mix(rim, PEARL, max(0.5 - 75.0 * abs(d - 0.281), 0.0));
    } else if d < 0.321 {
        c = INK;
    } else if abs(x) + abs(y) < 0.472 && d > 0.354 {
        c = select(WOOD, rim, x * y > 0.0);
    }
    return c;
}

@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let uv = clamp(v.uv, vec2<f32>(0.0), vec2<f32>(1.0));
    // What shows here: 0 the ground, 1 a veneer, 2 a stud.
    var what = 0;
    var q = vec2<f32>(0.0);
    var tone = 0.0;
    var lift = 0.0;
    var side = 0.0;
    // How far inside the grid, and the pixel's cell: a bare recess everywhere
    // unless a board says otherwise.
    var edge = 1.0;
    var info = vec4<f32>(0.0);
    var off = vec2<f32>(0.0);

    // A missing texture, or one without this display's row, leaves the bare
    // recess rather than showing another display's board. Every comparison
    // is written so that NaN fails it.
    let row = mp.params[0].x - 1.0;
    let given = mp.input0_size.z >= 0.5 && mp.input0_size.x >= CELLS + 2.0;
    if given && row >= 0.0 && row < mp.input0_size.y {
        let ty = floor(row) + 0.5;
        let grid = load_input0(vec2<f32>(CELLS + 0.5, ty));
        let more = load_input0(vec2<f32>(CELLS + 1.5, ty));
        let pitch = grid.z;
        let cols = grid.w;
        let rows = more.x;
        let h = more.y;
        if pitch >= 1.0 && cols >= 1.0 && rows >= 1.0 && h >= 1.0 {
            let local = uv * max(mp.params[0].zw, vec2<f32>(1.0)) - grid.xy;
            let span = vec2<f32>(cols, rows) * pitch;
            edge = min(min(local.x, span.x - local.x), min(local.y, span.y - local.y));
            let half_len = (pitch + h) * 0.5;
            let cell = clamp(floor(local / pitch), vec2<f32>(0.0), vec2<f32>(cols, rows) - 1.0);
            off = local - (cell + 0.5) * pitch;
            if edge >= 0.0 {
                info = load_input0(vec2<f32>(cell.y * cols + cell.x + 0.5, ty));
            }

            // The veneer in flight, over everything seated.
            let code = u32(clamp(more.z, 0.0, 255.0) + 0.5);
            let mode = code & 3u;
            if mode != 0u {
                let t = clamp(mp.params[0].y, 0.0, 1.0);
                let pin_row = floor((more.w + 0.5) / cols);
                let pin = (vec2<f32>(more.w - pin_row * cols, pin_row) + 0.5) * pitch;
                let d = direction((code >> 4u) & 3u);
                var axis = d;
                // A last veneer drops in between two studs, growing as it comes.
                var at = pin + d * pitch * 0.5;
                var scale = 0.02 + 0.98 * t;
                if mode == 1u {
                    // One in line slides through its pin.
                    at = pin + d * pitch * (t - 0.5);
                    scale = 1.0;
                } else if mode == 2u {
                    // One at a right angle swings about its pin.
                    let a = direction((code >> 6u) & 3u);
                    axis = cos(t * HALF_PI) * a + sin(t * HALF_PI) * d;
                    at = pin + axis * pitch * 0.5;
                    scale = 1.0;
                }
                // The face keeps the way it will be seated.
                let sign = select(1.0, -1.0, d.x + d.y < 0.0);
                let flip = select(-1.0, 1.0, d.y == 0.0);
                let r = (local - at) * (sign / scale);
                let turned = vec2<f32>(dot(r, axis), (r.y * axis.x - r.x * axis.y) * flip);
                let fq = turned / vec2<f32>(half_len, h);
                if abs(fq.x) <= 1.0 && abs(fq.y) <= 0.5 {
                    what = 1;
                    q = fq;
                    tone = f32((code >> 2u) & 3u);
                    // Its bevel catches a little more light halfway.
                    lift = t * (1.0 - t) * (128.0 / 255.0);
                }
            }

            if what == 0 {
                let kind = info.x;
                if kind >= 1.5 {
                    let toward = direction(u32(kind - 1.5));
                    let rel = off - toward * pitch * 0.5;
                    let lengthwise = select(rel.yx, rel, toward.y == 0.0);
                    let vq = lengthwise / vec2<f32>(half_len, h);
                    if abs(vq.x) <= 1.0 && abs(vq.y) <= 0.5 {
                        what = 1;
                        q = vq;
                        tone = info.y;
                    }
                } else if kind >= 0.5 {
                    let sq = off / h;
                    if max(abs(sq.x), abs(sq.y)) <= 0.5 {
                        what = 2;
                        q = sq;
                        side = h;
                    }
                }
            }
        }
    }

    var colour: vec3<f32>;
    if what == 1 {
        colour = min(veneer(q, tone) + lift, vec3<f32>(1.0));
    } else if what == 2 {
        colour = stud(q, side);
    } else {
        colour = ground(uv, edge, mp.env.z >= 0.5);
    }

    // A gold thread follows each joint the repair still moves along, a pale
    // one crosses each new seam, from cell centre to cell centre.
    let threads = u32(clamp(info.z, 0.0, 255.0) + 0.5);
    if threads != 0u {
        let across_row = thread_alpha(abs(off.y));
        let across_column = thread_alpha(abs(off.x));
        let east = select(0u, threads & 3u, off.x >= 0.0) | select(0u, (threads >> 2u) & 3u, off.x <= 0.0);
        let south = select(0u, (threads >> 4u) & 3u, off.y >= 0.0) | select(0u, (threads >> 6u) & 3u, off.y <= 0.0);
        let gilt = max(select(0.0, across_row, (east & 1u) != 0u), select(0.0, across_column, (south & 1u) != 0u));
        let nacre = max(select(0.0, across_row, (east & 2u) != 0u), select(0.0, across_column, (south & 2u) != 0u));
        colour = mix(colour, BRASS, gilt);
        colour = mix(colour, PEARL, nacre);
    }
    return vec4<f32>(colour, 1.0);
}
