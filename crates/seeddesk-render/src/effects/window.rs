//! WGSL implementations of seeddesk-appearance/src/appearance/window_effect/ templates using the
//! broker's window_parameters in 16 uniforms. Pass bounds are the window frame widened by margin so
//! overlays (flames, smoke, sparks) fit around the inner window frame.

use seeddesk_appearance::appearance::window_effect::{Effect, Kind};
use seeddesk_scene::{MaterialInput, NodeKind, RectF, SurfaceId};

use super::{fract, sd_mod, stepf, BuiltinEffect, Texels};

const MAIN: &str = r#"
fn window_size() -> vec2<f32> {
    return fx.rect.zw;
}

fn window_progress() -> f32 {
    return fx.clock.y;
}

fn window_time() -> f32 {
    return fx.clock.x;
}

fn window_cell(cell: vec2<f32>) -> f32 {
    var a = sd_mod(cell.x, 1021.0);
    var b = sd_mod(cell.y, 1019.0);
    a = sd_mod(a * a + b + 17.0, 1009.0);
    b = sd_mod(b * b + a + 29.0, 1013.0);
    var v = sd_mod(a * b, 1021.0);
    v = sd_mod(v * v + a + b, 1019.0);
    v = sd_mod(v * v, 1009.0);
    return v / 1008.0;
}

fn window_noise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = p - i;
    let u = f * f * (vec2<f32>(3.0) - 2.0 * f);
    let a = window_cell(i);
    let b = window_cell(i + vec2<f32>(1.0, 0.0));
    let c = window_cell(i + vec2<f32>(0.0, 1.0));
    let d = window_cell(i + vec2<f32>(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

// The surface's own premultiplied colour at `point` of the frame, nothing
// outside it.
fn window_sample(point: vec2<f32>) -> vec4<f32> {
    if point.x < 0.0 || point.y < 0.0 || point.x > 1.0 || point.y > 1.0 {
        return vec4<f32>(0.0);
    }
    return bilinear(point * fx.source.xy, true);
}

fn over(front: vec4<f32>, back: vec4<f32>) -> vec4<f32> {
    return front + back * (1.0 - front.a);
}

@fragment
fn fs_effect(input: EffectOut) -> @location(0) vec4<f32> {
    let p = input.position.xy;
    if clipped(p) {
        discard;
    }
    let point = (p - fx.rect.xy) / fx.rect.zw;
    let plain = fx.clock.w > 0.5;
    var shown = vec4<f32>(0.0);
    if point.x >= 0.0 && point.y >= 0.0 && point.x <= 1.0 && point.y <= 1.0 {
        let colour = window_sample(point);
        if plain {
            shown = colour;
        } else {
            shown = clamp(window_effect(point, colour), vec4<f32>(0.0), vec4<f32>(1.0));
        }
    }
    if !plain {
        var o = clamp(window_overlay(point), vec4<f32>(0.0), vec4<f32>(1.0));
        o = vec4<f32>(min(o.rgb, vec3<f32>(o.a)), o.a);
        shown = over(o, shown);
    }
    return written_premul(shown * clamp(fx.clock.z, 0.0, 1.0));
}
"#;

const NO_OVERLAY: &str = r#"
fn window_overlay(point: vec2<f32>) -> vec4<f32> {
    return vec4<f32>(0.0);
}
"#;

const BURN: &str = r#"
fn burn_base(point: vec2<f32>, pixel: vec2<f32>) -> f32 {
    let spread = fx.params[2].x;
    let rising = 1.0 - clamp(point.y, 0.0, 1.0);
    if spread <= 0.0 {
        return rising;
    }
    let origin = fx.params[3].zw * window_size();
    let reach = max(length(max(origin, window_size() - origin)), 1.0);
    return mix(rising, length(pixel - origin) / reach, spread);
}

// The field, and the noise it is ragged by.
fn burn_field(point: vec2<f32>, pixel: vec2<f32>) -> vec2<f32> {
    let grain = fx.params[1].w;
    let flame = fx.params[2].y;
    let n = window_noise(pixel / grain) * 0.65
        + window_noise(pixel / (grain * 0.35) + vec2<f32>(31.0)) * 0.35;
    var d = burn_base(point, pixel) * 0.6 + n * 0.4 - 0.2 * fx.params[2].x;
    if flame > 0.0 {
        let flicker = window_noise(pixel / (grain * 0.5) + vec2<f32>(77.0, 77.0 + window_time() * 2.5));
        d += (flicker - 0.5) * 0.04 * flame;
    }
    return vec2<f32>(d, n);
}

fn burn_front() -> f32 {
    let edge = fx.params[1].z;
    let spread = fx.params[2].x;
    let flame = fx.params[2].y;
    let lead = edge * (1.0 + 1.5 * fx.params[3].y) + 0.2 * spread + 0.021 * flame;
    let beyond = 0.03 * flame + 0.5 * flame * edge - 0.2 * spread;
    return (1.0 - window_progress()) * (1.0 + lead + 0.01 + beyond) - lead;
}

fn burn_least(point: vec2<f32>, pixel: vec2<f32>) -> f32 {
    return burn_base(point, pixel) * 0.6 - 0.02 * fx.params[2].y - 0.2 * fx.params[2].x - 0.001;
}

fn window_effect(point: vec2<f32>, colour: vec4<f32>) -> vec4<f32> {
    let ember = fx.params[0].xyz;
    let scorch = vec3<f32>(fx.params[0].w, fx.params[1].x, fx.params[1].y);
    let edge = fx.params[1].z;
    let flame = fx.params[2].y;
    let shimmer = fx.params[2].w;
    let brown = fx.params[3].y;
    let pixel = point * window_size();
    let front = burn_front();
    let band = 1.5 * brown;
    let behind = 0.5 * flame;
    let haze = select(0.0, 2.5, shimmer > 0.0);
    let least = burn_least(point, pixel);
    if (least + 0.402 + 0.04 * flame - front) / edge < -behind {
        return vec4<f32>(0.0);
    }
    if (least - front) / edge >= 1.0 + band + haze {
        return colour;
    }
    let field = burn_field(point, pixel);
    let n = field.y;
    let e = (field.x - front) / edge;
    if e < -behind {
        return vec4<f32>(0.0);
    }
    if e >= 1.0 + band + haze {
        return colour;
    }
    var seen = colour;
    if shimmer > 0.0 {
        let heat = (1.0 - sstep(1.0 + band * 0.5, 1.0 + band + haze, e))
            * sstep(0.0, 0.6, e) * min((1.0 - window_progress()) * 8.0, 1.0);
        if heat > 0.0 {
            let wave = vec2<f32>(
                window_noise(pixel / 11.0 + vec2<f32>(0.0, window_time() * 2.0)),
                window_noise(pixel / 11.0 + vec2<f32>(53.0, window_time() * 2.0))) - vec2<f32>(0.5);
            seen = window_sample(point + wave * (2.0 * shimmer * heat) / window_size());
        }
    }
    if e >= 1.0 + band {
        return seen;
    }
    let alpha = seen.a;
    var own = vec3<f32>(0.0);
    if alpha > 0.0 {
        own = seen.rgb / alpha;
    }
    if brown > 0.0 {
        let toward = select(1.0 - (e - 1.0) / band, 1.0, e < 1.0);
        let amount = clamp(brown * toward * toward * (0.75 + 0.5 * n * n), 0.0, 1.0);
        own = mix(own, own * vec3<f32>(0.86, 0.66, 0.44), amount);
        own = mix(own, scorch, amount * amount * 0.45);
    }
    if e >= 1.0 {
        return vec4<f32>(own * alpha, alpha);
    }
    let hot = mix(ember, vec3<f32>(1.0, 0.85, 0.45), flame * 0.6);
    if e >= 0.0 {
        var glow = mix(ember, scorch, sstep(0.0, 0.55, e));
        if flame > 0.0 {
            glow = mix(glow, hot, 1.0 - sstep(0.0, 0.14, e));
            let speck = window_cell(floor(pixel / 2.0) + vec2<f32>(401.0));
            let twinkle = 0.55 + 0.45 * sin(window_time() * 12.566 + speck * 40.0);
            let specks = stepf(0.9, speck) * sstep(0.08, 0.2, e)
                * (1.0 - sstep(0.15, 0.7, e)) * twinkle * flame;
            glow = mix(glow, ember, specks);
        }
        let shown = mix(glow, own, sstep(0.55, 1.0, e));
        return vec4<f32>(shown * alpha, alpha);
    }
    let t = -e / behind;
    if window_cell(floor(pixel / 3.0) + vec2<f32>(811.0)) < t {
        return vec4<f32>(0.0);
    }
    let ridge = 1.0 - abs(fract(n * 9.0) * 2.0 - 1.0);
    let ridge2 = ridge * ridge;
    let vein = ridge2 * ridge2 * ridge2;
    var shown = mix(hot, scorch * 0.35, sstep(0.0, 0.35, t));
    shown = mix(shown, ember, vein * (1.0 - t) * 0.85);
    return vec4<f32>(shown * alpha, alpha);
}

fn in_frame(q: vec2<f32>) -> bool {
    return q.x >= 0.0 && q.y >= 0.0 && q.x <= window_size().x && q.y <= window_size().y;
}

fn window_overlay(point: vec2<f32>) -> vec4<f32> {
    let ember = fx.params[0].xyz;
    let scorch = vec3<f32>(fx.params[0].w, fx.params[1].x, fx.params[1].y);
    let edge = fx.params[1].z;
    let flame = fx.params[2].y;
    let smoke = fx.params[2].z;
    let ash = fx.params[3].x;
    if flame <= 0.0 && smoke <= 0.0 && ash <= 0.0 {
        return vec4<f32>(0.0);
    }
    let time = window_time();
    let pixel = point * window_size();
    let front = burn_front();
    let height = 96.0 * flame + 24.0;
    var shown = vec4<f32>(0.0);
    let s = window_noise(vec2<f32>(pixel.x / 40.0, pixel.y / 40.0 + time * 1.0));
    let below = pixel + vec2<f32>((s - 0.5) * 30.0, height * (0.8 + 1.0 * s));
    var near = 0.0;
    var burned = 0.0;
    if in_frame(below) {
        let rough = (burn_least(below / window_size(), below) + 0.201 - front) / edge;
        near = sstep(-2.0, 0.0, rough) * (1.0 - sstep(0.0, 2.0, rough)) * sstep(0.0, 40.0, below.y);
    }
    if in_frame(pixel) {
        let here = (burn_least(point, pixel) + 0.201 - front) / edge;
        burned = 1.0 - sstep(-3.0, -0.5, here);
    }
    if smoke > 0.0 {
        let puff = smoke * 0.55 * near * (0.4 + 0.6 * s);
        let grey = mix(scorch, vec3<f32>(0.42, 0.40, 0.38), 0.7);
        shown = over(vec4<f32>(grey * puff, puff), shown);
    }
    if ash > 0.0 {
        let drift = pixel - vec2<f32>(sin(time * 2.0 + pixel.y / 37.0) * 6.0, time * 40.0);
        let cell = floor(drift / 22.0);
        let h = window_cell(cell + vec2<f32>(613.0));
        let at = (cell + vec2<f32>(0.2) + 0.6 * vec2<f32>(fract(h * 13.0), fract(h * 29.0))) * 22.0;
        let off = abs(drift - at);
        let flake = stepf(1.0 - 0.3 * ash, h) * stepf(off.x, 1.5) * stepf(off.y, 1.0) * burned
            * min(window_progress() * 6.0, 1.0);
        let flakes = mix(scorch * 0.5, vec3<f32>(0.55, 0.53, 0.50), fract(h * 7.0));
        shown = over(vec4<f32>(flakes * flake * 0.85, flake * 0.85), shown);
    }
    if flame > 0.0 {
        let lick = window_noise(vec2<f32>(pixel.x / 13.0, pixel.y / 30.0 + time * 2.4)) * 0.7
            + window_noise(vec2<f32>(pixel.x / 7.0 + 19.0, pixel.y / 16.0 + time * 2.4)) * 0.3;
        var heat = 0.0;
        for (var k: i32 = 0; k < 3; k += 1) {
            let rise = height * lick * f32(k) * 0.5;
            let q = pixel + vec2<f32>(0.0, rise);
            if !in_frame(q) {
                continue;
            }
            let least = burn_least(q / window_size(), q);
            if (least + 0.402 + 0.04 * flame - front) / edge < -0.6 || 0.5 < (least - front) / edge {
                continue;
            }
            let e = (burn_field(q / window_size(), q).x - front) / edge;
            let source = sstep(-0.35, 0.0, e) * (1.0 - sstep(0.02, 0.25, e));
            heat = max(heat, source * (1.0 - 0.75 * rise / height));
        }
        let body = sstep(0.3, 0.75, heat * (0.45 + 0.9 * lick));
        var fire = mix(ember * vec3<f32>(0.85, 0.3, 0.1), ember, sstep(0.2, 0.55, body));
        fire = mix(fire, vec3<f32>(1.0, 0.78, 0.3), sstep(0.6, 0.9, body));
        fire = mix(fire, vec3<f32>(1.0, 0.95, 0.8), sstep(0.97, 1.0, body));
        let glow = min(body * 1.6, 1.0) * min(flame * 1.1, 1.0) * 0.95;
        shown = over(vec4<f32>(fire * glow, glow), shown);
    }
    if ash > 0.0 {
        let drift = vec2<f32>(pixel.x + sin(time * 2.5 + pixel.y / 23.0) * 4.0, pixel.y + time * 110.0);
        let cell = floor(drift / 18.0);
        let h = window_cell(cell + vec2<f32>(211.0));
        let at = (cell + vec2<f32>(0.2) + 0.6 * vec2<f32>(fract(h * 13.0), fract(h * 29.0))) * 18.0;
        let spark = stepf(1.0 - 0.25 * ash, h) * (1.0 - sstep(0.8, 2.0, length(drift - at))) * near;
        let sparks = mix(ember, vec3<f32>(1.0, 0.95, 0.78), 0.5);
        shown = over(vec4<f32>(sparks * spark, spark), shown);
    }
    return shown;
}
"#;

const WIPE: &str = r#"
fn window_effect(point: vec2<f32>, colour: vec4<f32>) -> vec4<f32> {
    let direction = fx.params[0].x;
    let edge = fx.params[0].yzw;
    let glow = fx.params[1].x;
    let width = fx.params[1].y;
    let shade = fx.params[1].z;
    var along = point.y;
    var extent = window_size().y;
    if direction > 2.5 {
        along = 1.0 - point.x;
        extent = window_size().x;
    } else if direction > 1.5 {
        along = point.x;
        extent = window_size().x;
    } else if direction > 0.5 {
        along = 1.0 - point.y;
    }
    let behind = (window_progress() - along) * extent;
    if behind < 0.0 {
        return vec4<f32>(0.0);
    }
    if behind >= width {
        return colour;
    }
    let t = behind / width;
    let own = colour.rgb * (1.0 - shade * (1.0 - t));
    let lit = glow * (1.0 - t) * (1.0 - t);
    return vec4<f32>(mix(own, edge * colour.a, lit), colour.a);
}
"#;

const HOLOGRAM: &str = r#"
fn window_effect(point: vec2<f32>, colour: vec4<f32>) -> vec4<f32> {
    let tint = fx.params[0].xyz;
    let bands = fx.params[0].w;
    let strength = fx.params[1].x;
    let edge = fx.params[1].y;
    let extent = window_size().y;
    let behind = window_progress() * (extent + edge) - point.y * extent;
    if behind <= 0.0 {
        return vec4<f32>(0.0);
    }
    let settle = 1.0 - window_progress();
    let band = abs(fract(point.y * extent / bands) * 2.0 - 1.0);
    let k = strength * settle;
    let lit = select(0.0, 1.0 - behind / edge, behind < edge);
    let side = min(point.x, 1.0 - point.x) * window_size().x;
    let fringe = select(0.0, (1.0 - max(side, 0.0) / 6.0) * settle, side < 6.0);
    let keep = 1.0 - k * band * 0.7;
    let glow = k * 0.35 + lit * 0.9 + fringe * 0.6;
    return vec4<f32>(colour.rgb * keep + tint * colour.a * glow, colour.a);
}
"#;

const SLICES: &str = r#"
fn window_effect(point: vec2<f32>, colour: vec4<f32>) -> vec4<f32> {
    let height = fx.params[0].x;
    let spread = fx.params[0].y;
    let glow = vec3<f32>(fx.params[0].z, fx.params[0].w, fx.params[1].x);
    let fringe = fx.params[1].y;
    let row = floor(point.y * window_size().y / height);
    let delay = window_cell(vec2<f32>(row, 7.0)) * spread;
    let own = clamp((window_progress() - delay) / (1.0 - spread), 0.0, 1.0);
    let half_width = own * 0.5;
    let from_middle = abs(point.x - 0.5);
    if from_middle > half_width {
        return vec4<f32>(0.0);
    }
    let rim = (half_width - from_middle) * window_size().x;
    if own >= 1.0 || rim >= fringe {
        return colour;
    }
    let lit = 1.0 - rim / fringe;
    return vec4<f32>(mix(colour.rgb, glow * colour.a, lit), colour.a);
}
"#;

const GLITCH: &str = r#"
fn window_effect(point: vec2<f32>, colour: vec4<f32>) -> vec4<f32> {
    let block = fx.params[0].xy;
    let tint = vec3<f32>(fx.params[0].z, fx.params[0].w, fx.params[1].x);
    let jitter = fx.params[1].y;
    let cell = floor(point * window_size() / block);
    let since = window_progress() - window_cell(cell) * 0.85;
    if since <= 0.0 {
        return vec4<f32>(0.0);
    }
    var fresh = select(0.0, 1.0 - since / 0.15, since < 0.15);
    if window_cell(cell + vec2<f32>(57.0, 113.0)) >= jitter {
        fresh = 0.0;
    }
    if fresh <= 0.0 {
        return colour;
    }
    var own = vec3<f32>(0.0);
    if colour.a > 0.0 {
        own = colour.rgb / colour.a;
    }
    let shown = mix(own, mix(own.gbr, tint, 0.5), fresh);
    return vec4<f32>(shown * colour.a, colour.a);
}
"#;

const MATERIALISE: &str = r#"
fn window_effect(point: vec2<f32>, colour: vec4<f32>) -> vec4<f32> {
    let glow = fx.params[0].xyz;
    let grain = fx.params[0].w;
    let edge = fx.params[1].x;
    let pixel = point * window_size();
    let n = window_cell(floor(pixel / grain)) * 0.7
        + window_cell(floor(pixel / max(grain * 0.5, 1.0)) + vec2<f32>(91.0)) * 0.3;
    let formed = window_progress() * (1.0 + edge) - n;
    if formed <= 0.0 {
        return vec4<f32>(0.0);
    }
    if formed >= edge {
        return colour;
    }
    let t = formed / edge;
    var own = vec3<f32>(0.0);
    if colour.a > 0.0 {
        own = colour.rgb / colour.a;
    }
    return vec4<f32>(mix(glow, own, t * t) * colour.a, colour.a);
}
"#;

const FOLD: &str = r#"
fn window_effect(point: vec2<f32>, colour: vec4<f32>) -> vec4<f32> {
    let panels = fx.params[0].xy;
    let shade = fx.params[0].z;
    let crease = vec3<f32>(fx.params[0].w, fx.params[1].x, fx.params[1].y);
    let folded = 1.0 - window_progress();
    if folded <= 0.0 {
        return colour;
    }
    let across = clamp(point, vec2<f32>(0.0), vec2<f32>(1.0)) * panels;
    let cell = min(floor(across), panels - vec2<f32>(1.0));
    let within = across - cell;
    let facing = sd_mod(cell.x + cell.y, 2.0);
    let slope = select(1.0 - within.x, within.x, facing > 0.5);
    let dark = shade * folded * (0.35 + 0.65 * slope);
    let span = window_size() / panels;
    var near = 1000.0;
    if cell.x > 0.5 {
        near = min(near, within.x * span.x);
    }
    if cell.x < panels.x - 1.5 {
        near = min(near, (1.0 - within.x) * span.x);
    }
    if cell.y > 0.5 {
        near = min(near, within.y * span.y);
    }
    if cell.y < panels.y - 1.5 {
        near = min(near, (1.0 - within.y) * span.y);
    }
    let line = select(0.0, (1.0 - near / 2.0) * folded, near < 2.0);
    let shown = mix(colour.rgb * (1.0 - dark), crease * colour.a, line * 0.8);
    return vec4<f32>(shown, colour.a);
}
"#;

const PRISM: &str = r#"
fn prism_base(point: vec2<f32>, pixel: vec2<f32>) -> f32 {
    let spread = fx.params[3].y;
    let rising = 1.0 - clamp(point.y, 0.0, 1.0);
    if spread <= 0.0 {
        return rising;
    }
    let raw_origin = fx.params[3].zw;
    let origin_uv = select(raw_origin, vec2<f32>(0.5, 0.5), raw_origin.x <= 0.0 && raw_origin.y <= 0.0);
    let origin = origin_uv * window_size();
    let reach = max(length(max(origin, window_size() - origin)), 1.0);
    return mix(rising, length(pixel - origin) / reach, spread);
}

fn prism_jewel(idx: f32, sapphire: vec3<f32>, ruby: vec3<f32>, gold: vec3<f32>) -> vec3<f32> {
    let amethyst = mix(sapphire, ruby, 0.52);
    let emerald = mix(sapphire, gold, 0.48);
    let bucket = sd_mod(floor(idx), 5.0);
    if bucket < 0.5 {
        return sapphire;
    }
    if bucket < 1.5 {
        return amethyst;
    }
    if bucket < 2.5 {
        return emerald;
    }
    if bucket < 3.5 {
        return ruby;
    }
    return gold;
}

fn prism_cell_order(cell: vec2<f32>, shard: f32, ch: f32) -> f32 {
    let cell_px = (cell + vec2<f32>(0.5, 0.5)) * shard;
    let cell_uv = clamp(cell_px / max(window_size(), vec2<f32>(1.0, 1.0)), vec2<f32>(0.0), vec2<f32>(1.0));
    return clamp(prism_base(cell_uv, cell_px) * 0.58 + ch * 0.42, 0.0, 1.0);
}

fn window_effect(point: vec2<f32>, colour: vec4<f32>) -> vec4<f32> {
    if window_progress() >= 1.0 {
        return colour;
    }
    if window_progress() <= 0.0 {
        return vec4<f32>(0.0);
    }
    let sapphire = fx.params[0].xyz;
    let ruby = vec3<f32>(fx.params[0].w, fx.params[1].x, fx.params[1].y);
    let gold = vec3<f32>(fx.params[1].z, fx.params[1].w, fx.params[2].x);
    let shard = max(fx.params[2].y, 1.0);
    let dispersion = fx.params[2].z;
    let lead = max(fx.params[2].w, 1.0);
    let glint = fx.params[3].x;
    let pixel = point * window_size();
    let g = pixel / shard;
    let base_cell = floor(g);
    var d1 = 100.0;
    var d2 = 100.0;
    var cell1 = base_cell;
    var cell2 = base_cell;
    var off1 = vec2<f32>(0.0);
    for (var oy = -1; oy <= 1; oy++) {
        for (var ox = -1; ox <= 1; ox++) {
            let c = base_cell + vec2<f32>(f32(ox), f32(oy));
            let hx = window_cell(c + vec2<f32>(13.0, 7.0));
            let hy = window_cell(c + vec2<f32>(41.0, 29.0));
            let site = c + vec2<f32>(0.18 + 0.64 * hx, 0.18 + 0.64 * hy);
            let diff = g - site;
            let dist = length(diff);
            if dist < d1 {
                d2 = d1;
                cell2 = cell1;
                d1 = dist;
                cell1 = c;
                off1 = diff;
            } else if dist < d2 {
                d2 = dist;
                cell2 = c;
            }
        }
    }
    let edge_px = (d2 - d1) * shard * 0.5;
    let interior = sstep(0.0, max(lead * 0.75, 0.75), edge_px);
    let ch1 = window_cell(cell1 + vec2<f32>(71.0, 19.0));
    let ch2_a = window_cell(cell1 + vec2<f32>(107.0, 53.0));
    let ch1_b = window_cell(cell2 + vec2<f32>(71.0, 19.0));
    let order1 = prism_cell_order(cell1, shard, ch1);
    let order2 = prism_cell_order(cell2, shard, ch1_b);
    let order = mix(0.5 * (order1 + order2), order1, interior);
    let band = 0.28;
    let raw = (window_progress() * (1.0 + band) - order) / band;
    if raw <= 0.0 {
        return vec4<f32>(0.0);
    }
    let formed = clamp(raw, 0.0, 1.0);
    let presence = sstep(0.0, 0.22, formed);
    let settle_cap = 1.0 - sstep(0.88, 1.0, window_progress());
    let local_fx = (1.0 - sstep(0.32, 1.0, formed)) * settle_cap;
    let veil_fx = (1.0 - window_progress()) * settle_cap * 0.58;
    let crystal = clamp(max(local_fx, veil_fx), 0.0, 1.0);
    let tilt = vec2<f32>(ch1 - 0.5, ch2_a - 0.5);
    let tlen = max(length(tilt), 0.001);
    let dir = tilt / tlen;
    var own = vec3<f32>(0.0);
    var alpha = colour.a;
    if dispersion > 0.0 && crystal * interior > 0.001 {
        let shift = dir * (dispersion * crystal * interior) / max(window_size(), vec2<f32>(1.0, 1.0));
        let sr = window_sample(point + shift * 1.15);
        let sg = window_sample(point + shift * 0.25);
        let sb = window_sample(point - shift * 0.95);
        alpha = max(sg.a, 0.5 * (sr.a + sb.a));
        own = vec3<f32>(
            select(0.0, sr.r / sr.a, sr.a > 0.0),
            select(0.0, sg.g / sg.a, sg.a > 0.0),
            select(0.0, sb.b / sb.a, sb.a > 0.0)
        );
    } else if alpha > 0.0 {
        own = colour.rgb / alpha;
    }
    let jewel1 = prism_jewel(floor(ch1 * 5.0), sapphire, ruby, gold);
    let jewel2 = prism_jewel(floor(ch1_b * 5.0), sapphire, ruby, gold);
    let jewel = mix(0.5 * (jewel1 + jewel2), jewel1, interior);
    let facet = mix(0.84, 0.68 + 0.32 * clamp(0.5 + 0.75 * dot(off1, dir), 0.0, 1.0), interior);
    var tinted = mix(own, jewel * facet, crystal * 0.62);
    let bevel = exp(-abs(edge_px - lead * 1.35) / max(lead * 0.85, 0.85));
    let tw1 = 0.55 + 0.45 * sin(window_time() * 8.0 + ch1 * 31.4159);
    let tw2 = 0.55 + 0.45 * sin(window_time() * 8.0 + ch1_b * 31.4159);
    let twinkle = mix(0.5 * (tw1 + tw2), tw1, interior);
    let sheen = mix(gold, vec3<f32>(1.0, 0.98, 0.92), 0.45);
    tinted = mix(tinted, sheen, clamp(bevel * crystal * (0.42 + 0.58 * glint) * twinkle, 0.0, 0.85));
    let came = (1.0 - sstep(lead * 0.45, lead * 1.15, edge_px)) * sstep(0.0, 0.16, crystal);
    let ridge = 1.0 - sstep(0.0, lead * 0.42, edge_px);
    let lead_col = mix(vec3<f32>(0.04, 0.03, 0.07), gold * 0.38, ridge);
    let shown = mix(tinted, lead_col, came);
    let out_a = clamp(alpha * presence, 0.0, 1.0);
    return vec4<f32>(clamp(shown, vec3<f32>(0.0), vec3<f32>(1.0)) * out_a, out_a);
}

fn window_overlay(point: vec2<f32>) -> vec4<f32> {
    let glint = fx.params[3].x;
    if glint <= 0.0 || window_progress() <= 0.0 || window_progress() >= 1.0 {
        return vec4<f32>(0.0);
    }
    let pixel = point * window_size();
    let side = ceil(20.0 * glint);
    let top_m = ceil(28.0 * glint + 8.0);
    if pixel.x < -side || pixel.x > window_size().x + side
        || pixel.y < -top_m || pixel.y > window_size().y + side {
        return vec4<f32>(0.0);
    }
    let sapphire = fx.params[0].xyz;
    let ruby = vec3<f32>(fx.params[0].w, fx.params[1].x, fx.params[1].y);
    let gold = vec3<f32>(fx.params[1].z, fx.params[1].w, fx.params[2].x);
    let env = sin(clamp(window_progress(), 0.0, 1.0) * 3.14159265) * glint;
    let out_x = max(max(-pixel.x, pixel.x - window_size().x), 0.0);
    let out_top = max(-pixel.y, 0.0);
    let out_bot = max(pixel.y - window_size().y, 0.0);
    let m_fade = (1.0 - sstep(side * 0.5, side, out_x))
        * (1.0 - sstep(top_m * 0.55, top_m, out_top))
        * (1.0 - sstep(side * 0.5, side, out_bot));
    let clamped_px = clamp(pixel, vec2<f32>(0.0), window_size());
    let clamped_uv = clamped_px / max(window_size(), vec2<f32>(1.0, 1.0));
    let base_w = prism_base(clamped_uv, clamped_px);
    let front = window_progress() * 1.28;
    let near_front = 1.0 - sstep(0.08, 0.42, abs(base_w - front * 0.78));
    let rim = 1.0 - sstep(0.0, 26.0, min(
        min(abs(pixel.x), abs(pixel.x - window_size().x)),
        min(abs(pixel.y), abs(pixel.y - window_size().y))
    ));
    let activity = clamp(max(near_front, rim * 0.85), 0.0, 1.0) * env * m_fade;
    if activity <= 0.002 {
        return vec4<f32>(0.0);
    }
    let drift = pixel + vec2<f32>(
        sin(window_time() * 2.2 + pixel.y * 0.04) * 5.0,
        window_time() * 38.0 + (1.0 - window_progress()) * 26.0
    );
    let c = floor(drift / 22.0);
    let h = window_cell(c + vec2<f32>(311.0, 173.0));
    let h2 = window_cell(c + vec2<f32>(509.0, 227.0));
    let thresh = 1.0 - 0.55 * glint;
    let active_cell = sstep(thresh - 0.06, thresh + 0.06, h);
    let centre = (c + vec2<f32>(0.25 + 0.50 * h2, 0.25 + 0.50 * fract(h * 19.0))) * 22.0;
    let d = abs(drift - centre);
    let diamond = d.x * 1.15 + d.y * 0.95;
    let rad = 2.0 + 2.0 * fract(h * 11.0);
    let shard_a = (1.0 - sstep(rad - 0.9, rad + 0.9, diamond)) * active_cell * activity;
    let core = 1.0 - sstep(0.0, rad * 0.48, diamond);
    let jewel = prism_jewel(floor(h2 * 5.0), sapphire, ruby, gold);
    let col = mix(jewel, mix(gold, vec3<f32>(1.0, 0.99, 0.95), 0.65), core * 0.85);
    let a = clamp(shard_a * 0.95, 0.0, 1.0);
    return vec4<f32>(col * a, a);
}
"#;

pub(super) fn wgsl(effect: BuiltinEffect) -> String {
    let body = match effect {
        BuiltinEffect::Burn => return format!("{MAIN}{BURN}"),
        BuiltinEffect::Prism => return format!("{MAIN}{PRISM}"),
        BuiltinEffect::Wipe => WIPE,
        BuiltinEffect::Hologram => HOLOGRAM,
        BuiltinEffect::Slices => SLICES,
        BuiltinEffect::Glitch => GLITCH,
        BuiltinEffect::Materialise => MATERIALISE,
        BuiltinEffect::Fold => FOLD,
        other => unreachable!("{} is no window effect", other.name()),
    };
    format!("{MAIN}{NO_OVERLAY}{body}")
}

pub fn builtin(kind: Kind) -> BuiltinEffect {
    match kind {
        Kind::Burn => BuiltinEffect::Burn,
        Kind::Wipe => BuiltinEffect::Wipe,
        Kind::Hologram => BuiltinEffect::Hologram,
        Kind::Slices => BuiltinEffect::Slices,
        Kind::Glitch => BuiltinEffect::Glitch,
        Kind::Materialise => BuiltinEffect::Materialise,
        Kind::Fold => BuiltinEffect::Fold,
        Kind::Prism => BuiltinEffect::Prism,
    }
}

/// How far past its frame, left, top, right and bottom in logical pixels,
/// `effect` with parameters `v` draws its overlay: `Effect::margin`.
pub fn margin(effect: BuiltinEffect, v: &[f32; 16]) -> [f32; 4] {
    match effect {
        BuiltinEffect::Burn => {
            let (flame, smoke, ash) = (v[9], v[10], v[12]);
            if flame > 0.0 || smoke > 0.0 || ash > 0.0 {
                let height = 96.0 * flame + 24.0;
                [20.0, (height * 1.8 + 4.0).ceil(), 20.0, 0.0]
            } else {
                [0.0; 4]
            }
        }
        BuiltinEffect::Prism => {
            let glint = v[12];
            if glint > 0.0 {
                let side = (20.0 * glint).ceil();
                let top = (28.0 * glint + 8.0).ceil();
                [side, top, side, side]
            } else {
                [0.0; 4]
            }
        }
        _ => [0.0; 4],
    }
}

pub fn frame_of(effect: BuiltinEffect, bounds: RectF, v: &[f32; 16]) -> RectF {
    let [left, top, right, bottom] = margin(effect, v);
    RectF::new(
        bounds.x + left,
        bounds.y + top,
        (bounds.width - left - right).max(0.0),
        (bounds.height - top - bottom).max(0.0),
    )
}

pub fn window_effect_node(effect: &Effect, frame: RectF, surface: SurfaceId) -> NodeKind {
    let built = builtin(effect.kind);
    let uniforms = effect
        .fixed()
        .map(|fixed| fixed as f32 / seeddesk_appearance::appearance::window_effect::FIXED_POINT);
    let [left, top, right, bottom] = margin(built, &uniforms);
    NodeKind::MaterialPass {
        bounds: RectF::new(
            frame.x - left,
            frame.y - top,
            frame.width + left + right,
            frame.height + top + bottom,
        ),
        shader_id: built.shader_id(),
        uniforms,
        inputs: vec![MaterialInput::Surface(surface)],
        ping_pong_id: None,
        quality_cost: 0,
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct WindowMoment {
    pub size: [f32; 2],
    pub progress: f32,
    pub seconds: f32,
}

fn wmix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn wmix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        wmix(a[0], b[0], t),
        wmix(a[1], b[1], t),
        wmix(a[2], b[2], t),
    ]
}

fn cell(cell: [f32; 2]) -> f32 {
    let mut a = sd_mod(cell[0], 1021.0);
    let mut b = sd_mod(cell[1], 1019.0);
    a = sd_mod(a * a + b + 17.0, 1009.0);
    b = sd_mod(b * b + a + 29.0, 1013.0);
    let mut v = sd_mod(a * b, 1021.0);
    v = sd_mod(v * v + a + b, 1019.0);
    v = sd_mod(v * v, 1009.0);
    v / 1008.0
}

fn noise(p: [f32; 2]) -> f32 {
    let i = [p[0].floor(), p[1].floor()];
    let f = [p[0] - i[0], p[1] - i[1]];
    let u = f.map(|f| f * f * (3.0 - 2.0 * f));
    let a = cell(i);
    let b = cell([i[0] + 1.0, i[1]]);
    let c = cell([i[0], i[1] + 1.0]);
    let d = cell([i[0] + 1.0, i[1] + 1.0]);
    wmix(wmix(a, b, u[0]), wmix(c, d, u[0]), u[1])
}

fn length(v: [f32; 2]) -> f32 {
    (v[0] * v[0] + v[1] * v[1]).sqrt()
}

fn over(front: [f32; 4], back: [f32; 4]) -> [f32; 4] {
    std::array::from_fn(|i| front[i] + back[i] * (1.0 - front[3]))
}

fn premultiplied(colour: [f32; 3], alpha: f32) -> [f32; 4] {
    [
        colour[0] * alpha,
        colour[1] * alpha,
        colour[2] * alpha,
        alpha,
    ]
}

fn in_frame(pixel: [f32; 2], size: [f32; 2]) -> bool {
    pixel[0] >= 0.0 && pixel[1] >= 0.0 && pixel[0] <= size[0] && pixel[1] <= size[1]
}

use super::sstep as smoothstep;

struct Fire<'a> {
    v: &'a [f32; 16],
}

impl Fire<'_> {
    fn base(&self, point: [f32; 2], pixel: [f32; 2], size: [f32; 2]) -> f32 {
        let spread = self.v[8];
        let rising = 1.0 - point[1].clamp(0.0, 1.0);
        if spread <= 0.0 {
            return rising;
        }
        let origin = [self.v[14] * size[0], self.v[15] * size[1]];
        let reach = length([
            origin[0].max(size[0] - origin[0]),
            origin[1].max(size[1] - origin[1]),
        ])
        .max(1.0);
        wmix(
            rising,
            length([pixel[0] - origin[0], pixel[1] - origin[1]]) / reach,
            spread,
        )
    }

    fn field(&self, point: [f32; 2], pixel: [f32; 2], moment: WindowMoment) -> (f32, f32) {
        let grain = self.v[7];
        let flame = self.v[9];
        let n = noise(pixel.map(|p| p / grain)) * 0.65
            + noise(pixel.map(|p| p / (grain * 0.35) + 31.0)) * 0.35;
        let mut d = self.base(point, pixel, moment.size) * 0.6 + n * 0.4 - 0.2 * self.v[8];
        if flame > 0.0 {
            let flicker = noise([
                pixel[0] / (grain * 0.5) + 77.0,
                pixel[1] / (grain * 0.5) + (77.0 + moment.seconds * 2.5),
            ]);
            d += (flicker - 0.5) * 0.04 * flame;
        }
        (d, n)
    }

    fn front(&self, progress: f32) -> f32 {
        let (edge, spread, flame, brown) = (self.v[6], self.v[8], self.v[9], self.v[13]);
        let lead = edge * (1.0 + 1.5 * brown) + 0.2 * spread + 0.021 * flame;
        let beyond = 0.03 * flame + 0.5 * flame * edge - 0.2 * spread;
        (1.0 - progress) * (1.0 + lead + 0.01 + beyond) - lead
    }

    fn least(&self, point: [f32; 2], pixel: [f32; 2], size: [f32; 2]) -> f32 {
        self.base(point, pixel, size) * 0.6 - 0.02 * self.v[9] - 0.2 * self.v[8] - 0.001
    }
}

fn burn(
    v: &[f32; 16],
    point: [f32; 2],
    moment: WindowMoment,
    colour: [f32; 4],
    sample: &dyn Fn([f32; 2]) -> [f32; 4],
) -> [f32; 4] {
    let fire = Fire { v };
    let size = moment.size;
    let ember = [v[0], v[1], v[2]];
    let scorch = [v[3], v[4], v[5]];
    let (edge, flame, shimmer, brown) = (v[6], v[9], v[11], v[13]);
    let pixel = [point[0] * size[0], point[1] * size[1]];
    let front = fire.front(moment.progress);
    let band = 1.5 * brown;
    let behind = 0.5 * flame;
    let haze = if shimmer > 0.0 { 2.5 } else { 0.0 };
    let least = fire.least(point, pixel, size);
    if (least + 0.402 + 0.04 * flame - front) / edge < -behind {
        return [0.0; 4];
    }
    if (least - front) / edge >= 1.0 + band + haze {
        return colour;
    }
    let (d, n) = fire.field(point, pixel, moment);
    let e = (d - front) / edge;
    if e < -behind {
        return [0.0; 4];
    }
    if e >= 1.0 + band + haze {
        return colour;
    }
    let mut seen = colour;
    if shimmer > 0.0 {
        let heat = (1.0 - smoothstep(1.0 + band * 0.5, 1.0 + band + haze, e))
            * smoothstep(0.0, 0.6, e)
            * ((1.0 - moment.progress) * 8.0).min(1.0);
        if heat > 0.0 {
            let t = moment.seconds * 2.0;
            let wave = [
                noise([pixel[0] / 11.0, pixel[1] / 11.0 + t]) - 0.5,
                noise([pixel[0] / 11.0 + 53.0, pixel[1] / 11.0 + t]) - 0.5,
            ];
            let reach = 2.0 * shimmer * heat;
            seen = sample([
                point[0] + wave[0] * reach / size[0],
                point[1] + wave[1] * reach / size[1],
            ]);
        }
    }
    if e >= 1.0 + band {
        return seen;
    }
    let alpha = seen[3];
    let mut own = if alpha > 0.0 {
        [seen[0] / alpha, seen[1] / alpha, seen[2] / alpha]
    } else {
        [0.0; 3]
    };
    if brown > 0.0 {
        let toward = if e < 1.0 { 1.0 } else { 1.0 - (e - 1.0) / band };
        let amount = (brown * toward * toward * (0.75 + 0.5 * n * n)).clamp(0.0, 1.0);
        own = wmix3(own, [own[0] * 0.86, own[1] * 0.66, own[2] * 0.44], amount);
        own = wmix3(own, scorch, amount * amount * 0.45);
    }
    if e >= 1.0 {
        return premultiplied(own, alpha);
    }
    let hot = wmix3(ember, [1.0, 0.85, 0.45], flame * 0.6);
    if e >= 0.0 {
        let mut glow = wmix3(ember, scorch, smoothstep(0.0, 0.55, e));
        if flame > 0.0 {
            glow = wmix3(glow, hot, 1.0 - smoothstep(0.0, 0.14, e));
            let speck = cell([
                (pixel[0] / 2.0).floor() + 401.0,
                (pixel[1] / 2.0).floor() + 401.0,
            ]);
            let twinkle = 0.55 + 0.45 * (moment.seconds * 12.566 + speck * 40.0).sin();
            let specks = stepf(0.9, speck)
                * smoothstep(0.08, 0.2, e)
                * (1.0 - smoothstep(0.15, 0.7, e))
                * twinkle
                * flame;
            glow = wmix3(glow, ember, specks);
        }
        return premultiplied(wmix3(glow, own, smoothstep(0.55, 1.0, e)), alpha);
    }
    let t = -e / behind;
    if cell([
        (pixel[0] / 3.0).floor() + 811.0,
        (pixel[1] / 3.0).floor() + 811.0,
    ]) < t
    {
        return [0.0; 4];
    }
    let vein = (1.0 - (fract(n * 9.0) * 2.0 - 1.0).abs()).powf(6.0);
    let shown = wmix3(
        hot,
        [scorch[0] * 0.35, scorch[1] * 0.35, scorch[2] * 0.35],
        smoothstep(0.0, 0.35, t),
    );
    premultiplied(wmix3(shown, ember, vein * (1.0 - t) * 0.85), alpha)
}

fn burn_overlay(v: &[f32; 16], point: [f32; 2], moment: WindowMoment) -> [f32; 4] {
    let fire = Fire { v };
    let size = moment.size;
    let ember = [v[0], v[1], v[2]];
    let scorch = [v[3], v[4], v[5]];
    let (edge, flame, smoke, ash) = (v[6], v[9], v[10], v[12]);
    if flame <= 0.0 && smoke <= 0.0 && ash <= 0.0 {
        return [0.0; 4];
    }
    let time = moment.seconds;
    let pixel = [point[0] * size[0], point[1] * size[1]];
    let front = fire.front(moment.progress);
    let height = 96.0 * flame + 24.0;
    let mut shown = [0.0; 4];
    let s = noise([pixel[0] / 40.0, pixel[1] / 40.0 + time * 1.0]);
    let below = [
        pixel[0] + (s - 0.5) * 30.0,
        pixel[1] + height * (0.8 + 1.0 * s),
    ];
    let mut near = 0.0;
    let mut burned = 0.0;
    if in_frame(below, size) {
        let place = [below[0] / size[0], below[1] / size[1]];
        let rough = (fire.least(place, below, size) + 0.201 - front) / edge;
        near = smoothstep(-2.0, 0.0, rough)
            * (1.0 - smoothstep(0.0, 2.0, rough))
            * smoothstep(0.0, 40.0, below[1]);
    }
    if in_frame(pixel, size) {
        let here = (fire.least(point, pixel, size) + 0.201 - front) / edge;
        burned = 1.0 - smoothstep(-3.0, -0.5, here);
    }
    if smoke > 0.0 {
        let puff = smoke * 0.55 * near * (0.4 + 0.6 * s);
        let grey = wmix3(scorch, [0.42, 0.40, 0.38], 0.7);
        shown = over(premultiplied(grey, puff), shown);
    }
    if ash > 0.0 {
        let drift = [
            pixel[0] - (time * 2.0 + pixel[1] / 37.0).sin() * 6.0,
            pixel[1] - time * 40.0,
        ];
        let at_cell = drift.map(|p| (p / 22.0).floor());
        let h = cell([at_cell[0] + 613.0, at_cell[1] + 613.0]);
        let at = [
            (at_cell[0] + 0.2 + 0.6 * fract(h * 13.0)) * 22.0,
            (at_cell[1] + 0.2 + 0.6 * fract(h * 29.0)) * 22.0,
        ];
        let off = [(drift[0] - at[0]).abs(), (drift[1] - at[1]).abs()];
        let flake = stepf(1.0 - 0.3 * ash, h)
            * stepf(off[0], 1.5)
            * stepf(off[1], 1.0)
            * burned
            * (moment.progress * 6.0).min(1.0);
        let flakes = wmix3(
            [scorch[0] * 0.5, scorch[1] * 0.5, scorch[2] * 0.5],
            [0.55, 0.53, 0.50],
            fract(h * 7.0),
        );
        shown = over(premultiplied(flakes, flake * 0.85), shown);
    }
    if flame > 0.0 {
        let lick = noise([pixel[0] / 13.0, pixel[1] / 30.0 + time * 2.4]) * 0.7
            + noise([pixel[0] / 7.0 + 19.0, pixel[1] / 16.0 + time * 2.4]) * 0.3;
        let mut heat: f32 = 0.0;
        for k in 0..3_u8 {
            let rise = height * lick * f32::from(k) * 0.5;
            let q = [pixel[0], pixel[1] + rise];
            if !in_frame(q, size) {
                continue;
            }
            let place = [q[0] / size[0], q[1] / size[1]];
            let least = fire.least(place, q, size);
            if (least + 0.402 + 0.04 * flame - front) / edge < -0.6 || (least - front) / edge > 0.5
            {
                continue;
            }
            let (d, _) = fire.field(place, q, moment);
            let e = (d - front) / edge;
            let source = smoothstep(-0.35, 0.0, e) * (1.0 - smoothstep(0.02, 0.25, e));
            heat = heat.max(source * (1.0 - 0.75 * rise / height));
        }
        let body = smoothstep(0.3, 0.75, heat * (0.45 + 0.9 * lick));
        let mut burning = wmix3(
            [ember[0] * 0.85, ember[1] * 0.3, ember[2] * 0.1],
            ember,
            smoothstep(0.2, 0.55, body),
        );
        burning = wmix3(burning, [1.0, 0.78, 0.3], smoothstep(0.6, 0.9, body));
        burning = wmix3(burning, [1.0, 0.95, 0.8], smoothstep(0.97, 1.0, body));
        let glow = (body * 1.6).min(1.0) * (flame * 1.1).min(1.0) * 0.95;
        shown = over(premultiplied(burning, glow), shown);
    }
    if ash > 0.0 {
        let drift = [
            pixel[0] + (time * 2.5 + pixel[1] / 23.0).sin() * 4.0,
            pixel[1] + time * 110.0,
        ];
        let at_cell = drift.map(|p| (p / 18.0).floor());
        let h = cell([at_cell[0] + 211.0, at_cell[1] + 211.0]);
        let at = [
            (at_cell[0] + 0.2 + 0.6 * fract(h * 13.0)) * 18.0,
            (at_cell[1] + 0.2 + 0.6 * fract(h * 29.0)) * 18.0,
        ];
        let spark = stepf(1.0 - 0.25 * ash, h)
            * (1.0 - smoothstep(0.8, 2.0, length([drift[0] - at[0], drift[1] - at[1]])))
            * near;
        let sparks = wmix3(ember, [1.0, 0.95, 0.78], 0.5);
        shown = over(premultiplied(sparks, spark), shown);
    }
    shown
}

/// What `effect` makes of `colour`, premultiplied, at `point` of its frame:
/// the WGSL `window_effect`, unclamped.
pub(crate) fn apply(
    effect: BuiltinEffect,
    v: &[f32; 16],
    point: [f32; 2],
    moment: WindowMoment,
    colour: [f32; 4],
    sample: &dyn Fn([f32; 2]) -> [f32; 4],
) -> [f32; 4] {
    let size = moment.size;
    let progress = moment.progress;
    let alpha = colour[3];
    match effect {
        BuiltinEffect::Burn => burn(v, point, moment, colour, sample),
        BuiltinEffect::Wipe => {
            let direction = v[0];
            let edge = [v[1], v[2], v[3]];
            let (glow, width, shade) = (v[4], v[5], v[6]);
            let (along, extent) = if direction > 2.5 {
                (1.0 - point[0], size[0])
            } else if direction > 1.5 {
                (point[0], size[0])
            } else if direction > 0.5 {
                (1.0 - point[1], size[1])
            } else {
                (point[1], size[1])
            };
            let behind = (progress - along) * extent;
            if behind < 0.0 {
                return [0.0; 4];
            }
            if behind >= width {
                return colour;
            }
            let t = behind / width;
            let lit = glow * (1.0 - t) * (1.0 - t);
            let mut shown = [0.0, 0.0, 0.0, alpha];
            for channel in 0..3 {
                let own = colour[channel] * (1.0 - shade * (1.0 - t));
                shown[channel] = wmix(own, edge[channel] * alpha, lit);
            }
            shown
        }
        BuiltinEffect::Hologram => {
            let tint = [v[0], v[1], v[2]];
            let (bands, strength, edge) = (v[3], v[4], v[5]);
            let extent = size[1];
            let behind = progress * (extent + edge) - point[1] * extent;
            if behind <= 0.0 {
                return [0.0; 4];
            }
            let settle = 1.0 - progress;
            let band = (fract(point[1] * extent / bands) * 2.0 - 1.0).abs();
            let k = strength * settle;
            let lit = if behind < edge {
                1.0 - behind / edge
            } else {
                0.0
            };
            let side = point[0].min(1.0 - point[0]) * size[0];
            let fringe = if side < 6.0 {
                (1.0 - side.max(0.0) / 6.0) * settle
            } else {
                0.0
            };
            let keep = 1.0 - k * band * 0.7;
            let glow = k * 0.35 + lit * 0.9 + fringe * 0.6;
            [
                colour[0] * keep + tint[0] * alpha * glow,
                colour[1] * keep + tint[1] * alpha * glow,
                colour[2] * keep + tint[2] * alpha * glow,
                alpha,
            ]
        }
        BuiltinEffect::Slices => {
            let (height, spread) = (v[0], v[1]);
            let glow = [v[2], v[3], v[4]];
            let fringe = v[5];
            let row = (point[1] * size[1] / height).floor();
            let delay = cell([row, 7.0]) * spread;
            let own = ((progress - delay) / (1.0 - spread)).clamp(0.0, 1.0);
            let half_width = own * 0.5;
            let from = (point[0] - 0.5).abs();
            if from > half_width {
                return [0.0; 4];
            }
            let rim = (half_width - from) * size[0];
            if own >= 1.0 || rim >= fringe {
                return colour;
            }
            let lit = 1.0 - rim / fringe;
            [
                wmix(colour[0], glow[0] * alpha, lit),
                wmix(colour[1], glow[1] * alpha, lit),
                wmix(colour[2], glow[2] * alpha, lit),
                alpha,
            ]
        }
        BuiltinEffect::Glitch => {
            let block = [v[0], v[1]];
            let tint = [v[2], v[3], v[4]];
            let jitter = v[5];
            let at = [
                (point[0] * size[0] / block[0]).floor(),
                (point[1] * size[1] / block[1]).floor(),
            ];
            let since = progress - cell(at) * 0.85;
            if since <= 0.0 {
                return [0.0; 4];
            }
            let mut fresh = if since < 0.15 {
                1.0 - since / 0.15
            } else {
                0.0
            };
            if cell([at[0] + 57.0, at[1] + 113.0]) >= jitter {
                fresh = 0.0;
            }
            if fresh <= 0.0 {
                return colour;
            }
            let own = if alpha > 0.0 {
                [colour[0] / alpha, colour[1] / alpha, colour[2] / alpha]
            } else {
                [0.0; 3]
            };
            let swapped = [own[1], own[2], own[0]];
            let mut shown = [0.0, 0.0, 0.0, alpha];
            for channel in 0..3 {
                shown[channel] = wmix(
                    own[channel],
                    wmix(swapped[channel], tint[channel], 0.5),
                    fresh,
                ) * alpha;
            }
            shown
        }
        BuiltinEffect::Materialise => {
            let glow = [v[0], v[1], v[2]];
            let (grain, edge) = (v[3], v[4]);
            let pixel = [point[0] * size[0], point[1] * size[1]];
            let fine = (grain * 0.5).max(1.0);
            let n = cell(pixel.map(|p| (p / grain).floor())) * 0.7
                + cell(pixel.map(|p| (p / fine).floor() + 91.0)) * 0.3;
            let formed = progress * (1.0 + edge) - n;
            if formed <= 0.0 {
                return [0.0; 4];
            }
            if formed >= edge {
                return colour;
            }
            let t = formed / edge;
            let mut shown = [0.0, 0.0, 0.0, alpha];
            for channel in 0..3 {
                let own = if alpha > 0.0 {
                    colour[channel] / alpha
                } else {
                    0.0
                };
                shown[channel] = wmix(glow[channel], own, t * t) * alpha;
            }
            shown
        }
        BuiltinEffect::Fold => {
            let panels = [v[0], v[1]];
            let shade = v[2];
            let crease = [v[3], v[4], v[5]];
            let folded = 1.0 - progress;
            if folded <= 0.0 {
                return colour;
            }
            let across = [0, 1].map(|axis| point[axis].clamp(0.0, 1.0) * panels[axis]);
            let at = [0, 1].map(|axis| across[axis].floor().min(panels[axis] - 1.0));
            let within = [0, 1].map(|axis| across[axis] - at[axis]);
            let facing = sd_mod(at[0] + at[1], 2.0);
            let slope = if facing > 0.5 {
                within[0]
            } else {
                1.0 - within[0]
            };
            let dark = shade * folded * (0.35 + 0.65 * slope);
            let span = [size[0] / panels[0], size[1] / panels[1]];
            let mut near: f32 = 1000.0;
            for axis in 0..2 {
                if at[axis] > 0.5 {
                    near = near.min(within[axis] * span[axis]);
                }
                if at[axis] < panels[axis] - 1.5 {
                    near = near.min((1.0 - within[axis]) * span[axis]);
                }
            }
            let line = if near < 2.0 {
                (1.0 - near / 2.0) * folded
            } else {
                0.0
            };
            [
                wmix(colour[0] * (1.0 - dark), crease[0] * alpha, line * 0.8),
                wmix(colour[1] * (1.0 - dark), crease[1] * alpha, line * 0.8),
                wmix(colour[2] * (1.0 - dark), crease[2] * alpha, line * 0.8),
                alpha,
            ]
        }
        BuiltinEffect::Prism => prism(v, point, moment, colour, sample),
        _ => colour,
    }
}

fn prism_base(v: &[f32; 16], point: [f32; 2], pixel: [f32; 2], size: [f32; 2]) -> f32 {
    let spread = v[13];
    let rising = 1.0 - point[1].clamp(0.0, 1.0);
    if spread <= 0.0 {
        return rising;
    }
    let raw_origin = [v[14], v[15]];
    let origin_uv = if raw_origin[0] <= 0.0 && raw_origin[1] <= 0.0 {
        [0.5, 0.5]
    } else {
        raw_origin
    };
    let origin = [origin_uv[0] * size[0], origin_uv[1] * size[1]];
    let reach = length([
        origin[0].max(size[0] - origin[0]),
        origin[1].max(size[1] - origin[1]),
    ])
    .max(1.0);
    wmix(
        rising,
        length([pixel[0] - origin[0], pixel[1] - origin[1]]) / reach,
        spread,
    )
}

fn prism_jewel(idx: f32, sapphire: [f32; 3], ruby: [f32; 3], gold: [f32; 3]) -> [f32; 3] {
    let amethyst = wmix3(sapphire, ruby, 0.52);
    let emerald = wmix3(sapphire, gold, 0.48);
    let bucket = sd_mod(idx.floor(), 5.0);
    if bucket < 0.5 {
        sapphire
    } else if bucket < 1.5 {
        amethyst
    } else if bucket < 2.5 {
        emerald
    } else if bucket < 3.5 {
        ruby
    } else {
        gold
    }
}

fn prism_cell_order(v: &[f32; 16], at: [f32; 2], shard: f32, ch: f32, size: [f32; 2]) -> f32 {
    let cell_px = [(at[0] + 0.5) * shard, (at[1] + 0.5) * shard];
    let cell_uv = [
        (cell_px[0] / size[0].max(1.0)).clamp(0.0, 1.0),
        (cell_px[1] / size[1].max(1.0)).clamp(0.0, 1.0),
    ];
    (prism_base(v, cell_uv, cell_px, size) * 0.58 + ch * 0.42).clamp(0.0, 1.0)
}

fn prism(
    v: &[f32; 16],
    point: [f32; 2],
    moment: WindowMoment,
    colour: [f32; 4],
    sample: &dyn Fn([f32; 2]) -> [f32; 4],
) -> [f32; 4] {
    if moment.progress >= 1.0 {
        return colour;
    }
    if moment.progress <= 0.0 {
        return [0.0; 4];
    }
    let size = moment.size;
    let sapphire = [v[0], v[1], v[2]];
    let ruby = [v[3], v[4], v[5]];
    let gold = [v[6], v[7], v[8]];
    let shard = v[9].max(1.0);
    let dispersion = v[10];
    let lead = v[11].max(1.0);
    let glint = v[12];
    let pixel = [point[0] * size[0], point[1] * size[1]];
    let g = [pixel[0] / shard, pixel[1] / shard];
    let base_cell = [g[0].floor(), g[1].floor()];
    let mut d1 = 100.0_f32;
    let mut d2 = 100.0_f32;
    let mut cell1 = base_cell;
    let mut cell2 = base_cell;
    let mut off1 = [0.0_f32; 2];
    for oy in -1..=1 {
        for ox in -1..=1 {
            let c = [base_cell[0] + ox as f32, base_cell[1] + oy as f32];
            let hx = cell([c[0] + 13.0, c[1] + 7.0]);
            let hy = cell([c[0] + 41.0, c[1] + 29.0]);
            let site = [c[0] + 0.18 + 0.64 * hx, c[1] + 0.18 + 0.64 * hy];
            let diff = [g[0] - site[0], g[1] - site[1]];
            let dist = length(diff);
            if dist < d1 {
                d2 = d1;
                cell2 = cell1;
                d1 = dist;
                cell1 = c;
                off1 = diff;
            } else if dist < d2 {
                d2 = dist;
                cell2 = c;
            }
        }
    }
    let edge_px = (d2 - d1) * shard * 0.5;
    let interior = smoothstep(0.0, (lead * 0.75).max(0.75), edge_px);
    let ch1 = cell([cell1[0] + 71.0, cell1[1] + 19.0]);
    let ch2_a = cell([cell1[0] + 107.0, cell1[1] + 53.0]);
    let ch1_b = cell([cell2[0] + 71.0, cell2[1] + 19.0]);
    let order1 = prism_cell_order(v, cell1, shard, ch1, size);
    let order2 = prism_cell_order(v, cell2, shard, ch1_b, size);
    let order = wmix(0.5 * (order1 + order2), order1, interior);
    let band = 0.28;
    let raw = (moment.progress * (1.0 + band) - order) / band;
    if raw <= 0.0 {
        return [0.0; 4];
    }
    let formed = raw.clamp(0.0, 1.0);
    let presence = smoothstep(0.0, 0.22, formed);
    let settle_cap = 1.0 - smoothstep(0.88, 1.0, moment.progress);
    let local_fx = (1.0 - smoothstep(0.32, 1.0, formed)) * settle_cap;
    let veil_fx = (1.0 - moment.progress) * settle_cap * 0.58;
    let crystal = local_fx.max(veil_fx).clamp(0.0, 1.0);
    let tilt = [ch1 - 0.5, ch2_a - 0.5];
    let tlen = length(tilt).max(0.001);
    let dir = [tilt[0] / tlen, tilt[1] / tlen];
    let (own, alpha) = if dispersion > 0.0 && crystal * interior > 0.001 {
        let shift = [
            dir[0] * (dispersion * crystal * interior) / size[0].max(1.0),
            dir[1] * (dispersion * crystal * interior) / size[1].max(1.0),
        ];
        let sr = sample([point[0] + shift[0] * 1.15, point[1] + shift[1] * 1.15]);
        let sg = sample([point[0] + shift[0] * 0.25, point[1] + shift[1] * 0.25]);
        let sb = sample([point[0] - shift[0] * 0.95, point[1] - shift[1] * 0.95]);
        let a = sg[3].max(0.5 * (sr[3] + sb[3]));
        let rgb = [
            if sr[3] > 0.0 { sr[0] / sr[3] } else { 0.0 },
            if sg[3] > 0.0 { sg[1] / sg[3] } else { 0.0 },
            if sb[3] > 0.0 { sb[2] / sb[3] } else { 0.0 },
        ];
        (rgb, a)
    } else if colour[3] > 0.0 {
        (
            [
                colour[0] / colour[3],
                colour[1] / colour[3],
                colour[2] / colour[3],
            ],
            colour[3],
        )
    } else {
        ([0.0; 3], colour[3])
    };
    let jewel1 = prism_jewel((ch1 * 5.0).floor(), sapphire, ruby, gold);
    let jewel2 = prism_jewel((ch1_b * 5.0).floor(), sapphire, ruby, gold);
    let jewel = wmix3(wmix3(jewel1, jewel2, 0.5), jewel1, interior);
    let dot_off = off1[0] * dir[0] + off1[1] * dir[1];
    let facet = wmix(
        0.84,
        0.68 + 0.32 * (0.5 + 0.75 * dot_off).clamp(0.0, 1.0),
        interior,
    );
    let mut tinted = wmix3(
        own,
        [jewel[0] * facet, jewel[1] * facet, jewel[2] * facet],
        crystal * 0.62,
    );
    let bevel = (-((edge_px - lead * 1.35).abs()) / (lead * 0.85).max(0.85)).exp();
    let ten_pi = 10.0 * std::f32::consts::PI;
    let tw1 = 0.55 + 0.45 * (moment.seconds * 8.0 + ch1 * ten_pi).sin();
    let tw2 = 0.55 + 0.45 * (moment.seconds * 8.0 + ch1_b * ten_pi).sin();
    let twinkle = wmix(0.5 * (tw1 + tw2), tw1, interior);
    let sheen = wmix3(gold, [1.0, 0.98, 0.92], 0.45);
    tinted = wmix3(
        tinted,
        sheen,
        (bevel * crystal * (0.42 + 0.58 * glint) * twinkle).clamp(0.0, 0.85),
    );
    let came =
        (1.0 - smoothstep(lead * 0.45, lead * 1.15, edge_px)) * smoothstep(0.0, 0.16, crystal);
    let ridge = 1.0 - smoothstep(0.0, lead * 0.42, edge_px);
    let lead_col = wmix3(
        [0.04, 0.03, 0.07],
        [gold[0] * 0.38, gold[1] * 0.38, gold[2] * 0.38],
        ridge,
    );
    let shown = wmix3(tinted, lead_col, came).map(|c| c.clamp(0.0, 1.0));
    let out_a = (alpha * presence).clamp(0.0, 1.0);
    premultiplied(shown, out_a)
}

fn prism_overlay(v: &[f32; 16], point: [f32; 2], moment: WindowMoment) -> [f32; 4] {
    let glint = v[12];
    if glint <= 0.0 || moment.progress <= 0.0 || moment.progress >= 1.0 {
        return [0.0; 4];
    }
    let size = moment.size;
    let pixel = [point[0] * size[0], point[1] * size[1]];
    let side = (20.0 * glint).ceil();
    let top_m = (28.0 * glint + 8.0).ceil();
    if pixel[0] < -side
        || pixel[0] > size[0] + side
        || pixel[1] < -top_m
        || pixel[1] > size[1] + side
    {
        return [0.0; 4];
    }
    let sapphire = [v[0], v[1], v[2]];
    let ruby = [v[3], v[4], v[5]];
    let gold = [v[6], v[7], v[8]];
    let env = (moment.progress.clamp(0.0, 1.0) * std::f32::consts::PI).sin() * glint;
    let out_x = (-pixel[0]).max(pixel[0] - size[0]).max(0.0);
    let out_top = (-pixel[1]).max(0.0);
    let out_bot = (pixel[1] - size[1]).max(0.0);
    let m_fade = (1.0 - smoothstep(side * 0.5, side, out_x))
        * (1.0 - smoothstep(top_m * 0.55, top_m, out_top))
        * (1.0 - smoothstep(side * 0.5, side, out_bot));
    let clamped_px = [pixel[0].clamp(0.0, size[0]), pixel[1].clamp(0.0, size[1])];
    let clamped_uv = [
        clamped_px[0] / size[0].max(1.0),
        clamped_px[1] / size[1].max(1.0),
    ];
    let base_w = prism_base(v, clamped_uv, clamped_px, size);
    let front = moment.progress * 1.28;
    let near_front = 1.0 - smoothstep(0.08, 0.42, (base_w - front * 0.78).abs());
    let rim = 1.0
        - smoothstep(
            0.0,
            26.0,
            pixel[0]
                .abs()
                .min((pixel[0] - size[0]).abs())
                .min(pixel[1].abs().min((pixel[1] - size[1]).abs())),
        );
    let activity = near_front.max(rim * 0.85).clamp(0.0, 1.0) * env * m_fade;
    if activity <= 0.002 {
        return [0.0; 4];
    }
    let drift = [
        pixel[0] + (moment.seconds * 2.2 + pixel[1] * 0.04).sin() * 5.0,
        pixel[1] + moment.seconds * 38.0 + (1.0 - moment.progress) * 26.0,
    ];
    let c = [(drift[0] / 22.0).floor(), (drift[1] / 22.0).floor()];
    let h = cell([c[0] + 311.0, c[1] + 173.0]);
    let h2 = cell([c[0] + 509.0, c[1] + 227.0]);
    let thresh = 1.0 - 0.55 * glint;
    let active_cell = smoothstep(thresh - 0.06, thresh + 0.06, h);
    let centre = [
        (c[0] + 0.25 + 0.50 * h2) * 22.0,
        (c[1] + 0.25 + 0.50 * fract(h * 19.0)) * 22.0,
    ];
    let d = [(drift[0] - centre[0]).abs(), (drift[1] - centre[1]).abs()];
    let diamond = d[0] * 1.15 + d[1] * 0.95;
    let rad = 2.0 + 2.0 * fract(h * 11.0);
    let shard_a = (1.0 - smoothstep(rad - 0.9, rad + 0.9, diamond)) * active_cell * activity;
    let core = 1.0 - smoothstep(0.0, rad * 0.48, diamond);
    let jewel = prism_jewel((h2 * 5.0).floor(), sapphire, ruby, gold);
    let col = wmix3(jewel, wmix3(gold, [1.0, 0.99, 0.95], 0.65), core * 0.85);
    let a = (shard_a * 0.95).clamp(0.0, 1.0);
    premultiplied(col, a)
}

/// What `effect`'s overlay draws at `point` of its frame: the WGSL
/// `window_overlay`, unclamped.
pub(crate) fn overlay(
    effect: BuiltinEffect,
    v: &[f32; 16],
    point: [f32; 2],
    moment: WindowMoment,
) -> [f32; 4] {
    match effect {
        BuiltinEffect::Burn => burn_overlay(v, point, moment),
        BuiltinEffect::Prism => prism_overlay(v, point, moment),
        _ => [0.0; 4],
    }
}

/// What a window pass draws at `point` of its frame, premultiplied, before
/// its opacity: the WGSL fragment stage.
pub(crate) fn shade_pixel(
    effect: BuiltinEffect,
    v: &[f32; 16],
    point: [f32; 2],
    moment: WindowMoment,
    plain: bool,
    surface: &Texels<'_>,
) -> [f32; 4] {
    let sample = |at: [f32; 2]| {
        if at[0] < 0.0 || at[1] < 0.0 || at[0] > 1.0 || at[1] > 1.0 {
            [0.0; 4]
        } else {
            surface.bilinear(
                [at[0] * surface.width as f32, at[1] * surface.height as f32],
                true,
            )
        }
    };
    let mut shown = [0.0; 4];
    if (0.0..=1.0).contains(&point[0]) && (0.0..=1.0).contains(&point[1]) {
        let colour = sample(point);
        shown = if plain {
            colour
        } else {
            apply(effect, v, point, moment, colour, &sample).map(|c| c.clamp(0.0, 1.0))
        };
    }
    if !plain {
        let mut o = overlay(effect, v, point, moment).map(|c| c.clamp(0.0, 1.0));
        for channel in 0..3 {
            o[channel] = o[channel].min(o[3]);
        }
        shown = over(o, shown);
    }
    shown
}
