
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

// Tidepool's water basin: one damped Verlet wave equation over the display,
// stepped by the theme's module and never shown itself.
//
// State (input0, rgba32f): r = height now, g = height a step before,
// b = dry code (0 water, 1 window; MARK adds 2 where a window stood before),
// a = number of the last step that wrote it, so a step drawn again from an
// older picture changes nothing.
//
// input1 holds the windows: row `slot` lists up to 24 rectangles
// [left, top, right, bottom] as shares of that display, empty ones zero.
//
// mp.params[0] = [step number, ticks this step integrates, seconds per tick,
// slot * 8 + mode]; mp.params[1] = [c^2 per tick, damping per second,
// diffusion, displacement].

// Modes: 0 INIT, 1 DISPLACE, 2 ADVANCE (any other), 3 CLEAR, 4 MARK.
const MODE_INIT: f32 = 0.0;
const MODE_DISPLACE: f32 = 1.0;
const MODE_CLEAR: f32 = 3.0;
const MODE_MARK: f32 = 4.0;
const MAX_WALLS: i32 = 24;
const STEP_MODULUS: f32 = 8388608.0;
// Longest grid side the wave speed and spread are authored at.
const REF_SIDE: f32 = 160.0;

fn grid_size() -> vec2<i32> {
    return max(vec2<i32>(mp.target_size.xy), vec2<i32>(1));
}

// The basin at a cell already held within it.
fn state_at(q: vec2<i32>) -> vec4<f32> {
    return textureLoad(input0, q, 0);
}

fn load_state(p: vec2<i32>, size: vec2<i32>) -> vec4<f32> {
    return state_at(clamp(p, vec2<i32>(0), size - vec2<i32>(1)));
}

fn dry_now(code: f32) -> bool {
    return fract(code * 0.5) > 0.25;
}

fn dry_before(code: f32) -> bool {
    return code > 1.5;
}

// Whether a window of this display covers cell `p`: whether its centre lies
// within one, which is whether the cell lies within the window's edges
// rounded to whole cells, as the desktop's water mapped them.
fn covered(p: vec2<i32>, size: vec2<i32>, slot: i32) -> bool {
    let rows = vec2<i32>(mp.input1_size.xy);
    if mp.input1_size.z < 0.5 || rows.x < MAX_WALLS || rows.y <= slot {
        return false;
    }
    let centre = (vec2<f32>(p) + vec2<f32>(0.5)) / vec2<f32>(size);
    var dry = false;
    for (var i: i32 = 0; i < MAX_WALLS; i += 1) {
        let wall = textureLoad(input1, vec2<i32>(i, slot), 0);
        dry = dry || (all(centre > wall.xy) && all(centre <= wall.zw));
    }
    return dry;
}

// Whether step `number` comes after the one that wrote `last`: a fresh basin
// holds 0 and takes any step.
fn is_new(number: f32, last: f32) -> bool {
    if last < 0.5 {
        return true;
    }
    var ahead = number - last;
    if ahead < 0.0 {
        ahead += STEP_MODULUS;
    }
    return ahead > 0.5 && ahead < STEP_MODULUS * 0.5;
}

// Water a window now covers, or uncovered, is pushed up beside the edge that
// advanced and pulled down where one drew back.
fn displace(p: vec2<i32>, size: vec2<i32>, s: vec4<f32>, one_tick: f32, number: f32) -> vec4<f32> {
    var out = vec4<f32>(0.0, 0.0, 1.0, number);
    if !dry_now(s.b) {
        let was_dry = dry_before(s.b);
        let longest = f32(max(size.x, size.y));
        let band = clamp(i32(round(max(longest / REF_SIDE, 1.0))), 1, 4);
        var adv_w = 0.0;
        var ret_w = 0.0;
        for (var dir_i: i32 = 0; dir_i < 4; dir_i += 1) {
            var dir = vec2<i32>(-1, 0);
            if dir_i == 1 {
                dir = vec2<i32>(1, 0);
            } else if dir_i == 2 {
                dir = vec2<i32>(0, -1);
            } else if dir_i == 3 {
                dir = vec2<i32>(0, 1);
            }
            for (var d: i32 = 1; d <= 4; d += 1) {
                let q = p + dir * d;
                if d > band || any(q < vec2<i32>(0)) || any(q >= size) {
                    break;
                }
                let code = state_at(q).b;
                let before = code > 1.5;
                if dry_now(code) {
                    if !before {
                        adv_w = max(adv_w, f32(band + 1 - d));
                    }
                    break;
                }
                if was_dry && !before {
                    ret_w = max(ret_w, f32(band + 1 - d));
                    break;
                }
            }
        }
        let amount = mp.params[1].w;
        var impulse = 0.0;
        if adv_w > 0.0 {
            impulse = amount * adv_w / f32(band);
        } else if was_dry && ret_w > 0.0 {
            impulse = -amount * ret_w / f32(band);
        }
        let h_new = clamp(s.r + impulse, -2.0, 2.0);
        let hp_new = clamp(s.g + impulse / max(one_tick, 0.001), -2.0, 2.0);
        out = vec4<f32>(h_new, hp_new, 0.0, number);
    }
    return out;
}

// One damped Verlet step, windows and the display's edges reflecting the
// water.
fn advance(p: vec2<i32>, size: vec2<i32>, s: vec4<f32>, ticks: f32, gamma: f32, number: f32) -> vec4<f32> {
    var out = vec4<f32>(0.0, 0.0, 1.0, number);
    if !dry_now(s.b) {
        let h = s.r;
        let v_here = h - gamma * s.g;
        var lap_h = 0.0;
        var lap_v = 0.0;
        for (var n: i32 = 0; n < 4; n += 1) {
            var off = vec2<i32>(-1, 0);
            if n == 1 {
                off = vec2<i32>(1, 0);
            } else if n == 2 {
                off = vec2<i32>(0, -1);
            } else if n == 3 {
                off = vec2<i32>(0, 1);
            }
            let nb = load_state(p + off, size);
            if !dry_now(nb.b) {
                lap_h += nb.r - h;
                lap_v += (nb.r - gamma * nb.g) - v_here;
            }
        }
        let c2 = mp.params[1].x * ticks * ticks;
        let diffusion = mp.params[1].z;
        let h_next = clamp(gamma * (h + v_here) + c2 * lap_h + diffusion * lap_v, -2.0, 2.0);
        out = vec4<f32>(h_next, h, 0.0, number);
    }
    return out;
}

@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let size = grid_size();
    let p = clamp(vec2<i32>(floor(v.position.xy)), vec2<i32>(0), size - vec2<i32>(1));
    let s = state_at(p);
    let number = mp.params[0].x;
    let packed = floor(mp.params[0].w + 0.5);
    let slot_f = clamp(floor(packed / 8.0), 0.0, 7.0);
    let mode = packed - slot_f * 8.0;
    let slot = i32(slot_f);
    let ticks = clamp(mp.params[0].y, 0.0, 1.5);
    let tick_s = clamp(mp.params[0].z, 0.0, 1.0);
    let damping = max(mp.params[1].y, 0.0);

    // A display's basin may meet step numbers from before, after its display
    // took another slot or after a long rest: starting it over is always
    // taken, as no picture drawn again holds a step after its start.
    let starts = mode < MODE_INIT + 0.5;
    var out = s;
    if !(is_new(number, s.a) || (starts && abs(number - s.a) > 0.5)) {
        // Drawn again from an older picture: the basin stays as it is.
        out = s;
    } else if starts {
        let dry = covered(p, size, slot);
        out = vec4<f32>(0.0, 0.0, select(0.0, 1.0, dry), number);
    } else if mode > MODE_MARK - 0.5 {
        let dry = covered(p, size, slot);
        // A basin nothing initialised yet had these windows all along.
        let fresh = s.a < 0.5;
        let before = select(dry_now(s.b), dry, fresh);
        let code = select(0.0, 1.0, dry) + select(0.0, 2.0, before);
        out = vec4<f32>(select(s.r, 0.0, fresh), select(s.g, 0.0, fresh), code, number);
    } else if mode > MODE_CLEAR - 0.5 {
        out = vec4<f32>(0.0, 0.0, select(0.0, 1.0, dry_now(s.b)), number);
    } else if mode < MODE_DISPLACE + 0.5 {
        out = displace(p, size, s, exp(-damping * tick_s), number);
    } else {
        out = advance(p, size, s, ticks, exp(-damping * ticks * tick_s), number);
    }
    return out;
}
