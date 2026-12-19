//! Living backgrounds (seeddesk:background/*) drawn beneath desktop art and windows, matching
//! templates in seeddesk-appearance/src/appearance/living_background/.
//! The 16 opaque-display uniforms hold 11 background params, 3 desktop RGB values at the hour
//! shown, time of day, and rain.

use seeddesk_appearance::appearance::living_background::{self, Spec, Surroundings};
use seeddesk_scene::{NodeKind, RectF};

use super::{fract, glsl_mod, mix, mix3, sd_mod, sstep, BuiltinEffect};

const MAIN: &str = r#"
fn base_colour() -> vec3<f32> {
    return vec3<f32>(fx.params[2].w, fx.params[3].x, fx.params[3].y);
}

fn day() -> f32 {
    return fx.params[3].z;
}

fn rain() -> f32 {
    return fx.params[3].w;
}

// Whether the specks thinner than a stroke of text are drawn too.
fn specks() -> bool {
    return fx.flags.y < 0.5;
}

fn bg_hash(cell: vec2<f32>) -> f32 {
    let x = sd_mod(cell.x, 64.0);
    let n = sd_mod(x * 37.0 + cell.y * 101.0 + 7.0, 251.0);
    return sd_mod(n * n + x * 13.0 + cell.y * 7.0, 257.0) / 257.0;
}

fn bg_noise(p: vec2<f32>) -> f32 {
    let cell = floor(p);
    let f = p - cell;
    let w = f * f * (vec2<f32>(3.0) - 2.0 * f);
    let a = bg_hash(cell);
    let b = bg_hash(cell + vec2<f32>(1.0, 0.0));
    let c = bg_hash(cell + vec2<f32>(0.0, 1.0));
    let d = bg_hash(cell + vec2<f32>(1.0, 1.0));
    return mix(mix(a, b, w.x), mix(c, d, w.x), w.y);
}

@fragment
fn fs_effect(input: EffectOut) -> @location(0) vec4<f32> {
    let p = input.position.xy;
    if clipped(p) {
        discard;
    }
    let size = fx.rect.zw;
    let uv = (p - fx.rect.xy) / size;
    let c = clamp(background(uv, size, fx.clock.x), vec3<f32>(0.0), vec3<f32>(1.0));
    let a = clamp(fx.clock.z, 0.0, 1.0);
    return written_premul(vec4<f32>(c * a, a));
}
"#;

const STARFIELD: &str = r#"
fn background(uv: vec2<f32>, size: vec2<f32>, t: f32) -> vec3<f32> {
    let density = fx.params[0].x;
    let drift_speed = fx.params[0].y;
    let twinkle = fx.params[0].z;
    let star = vec3<f32>(fx.params[0].w, fx.params[1].x, fx.params[1].y);
    let nebula = vec3<f32>(fx.params[1].z, fx.params[1].w, fx.params[2].x);
    let nebula_strength = fx.params[2].y;
    let horizon_strength = fx.params[2].z;
    let px = uv * size;
    var c = base_colour();
    let q = vec2<f32>(px.x / size.y, uv.y) * 2.5;
    let drift = glsl_mod(t * 0.004, 64.0);
    let n = 0.6 * bg_noise(q + vec2<f32>(drift, 0.0))
        + 0.4 * bg_noise(q * 2.0 - vec2<f32>(drift * 2.0, 0.0));
    c = mix(c, nebula, nebula_strength * sstep(0.45, 0.9, n));
    for (var i: i32 = 0; i < 3; i += 1) {
        if !specks() {
            break;
        }
        let layer = f32(i);
        let cell = 64.0 - 18.0 * layer;
        let speed = drift_speed / (1.0 + layer * 1.5);
        let at_p = vec2<f32>(px.x + glsl_mod(t * speed, 64.0 * cell), px.y) / cell;
        let home = floor(at_p);
        let key = home + vec2<f32>(0.0, 97.0 * layer);
        if bg_hash(key) < density {
            let at = vec2<f32>(0.25 + 0.5 * bg_hash(key + vec2<f32>(11.0, 3.0)),
                0.25 + 0.5 * bg_hash(key + vec2<f32>(5.0, 17.0)));
            let radius = (1.2 + 1.3 * bg_hash(key + vec2<f32>(23.0, 29.0))) * (1.0 - 0.25 * layer);
            let d = length((at_p - home - at) * cell);
            let glow = 1.0 - sstep(0.0, radius, d);
            let phase = 6.2831853 * bg_hash(key + vec2<f32>(41.0, 7.0));
            let pace = 0.4 + 0.8 * bg_hash(key + vec2<f32>(2.0, 59.0));
            let shine = 1.0 - twinkle * 0.5 * (1.0 + sin(t * pace + phase));
            c = mix(c, star, glow * shine * (1.0 - 0.3 * layer));
        }
    }
    let horizon = 0.7;
    if specks() && uv.y > horizon {
        let depth = (uv.y - horizon) / (1.0 - horizon);
        let z = 1.0 / max(depth, 0.03);
        let rows = abs(fract(z * 0.6 - t * 0.04) - 0.5);
        let row_width = min(0.9 * z * z / ((1.0 - horizon) * size.y), 0.5);
        let across = (uv.x - 0.5) * size.x / size.y * z * 1.2;
        let columns = abs(fract(across) - 0.5);
        let column_width = min(1.8 * z / size.y, 0.5);
        let line = max(1.0 - sstep(0.0, row_width, 0.5 - rows),
            1.0 - sstep(0.0, column_width, 0.5 - columns));
        c = mix(c, star, horizon_strength * line * sstep(0.0, 0.6, depth));
    }
    return mix(c, star, horizon_strength * 0.35 * exp(-abs(uv.y - horizon) * 60.0));
}
"#;

const DESK_LIGHT: &str = r#"
fn background(uv: vec2<f32>, size: vec2<f32>, t: f32) -> vec3<f32> {
    let light_colour = vec3<f32>(fx.params[0].x, fx.params[0].y, fx.params[0].z);
    let strength = fx.params[0].w;
    let shade = fx.params[1].x;
    let lamp = vec3<f32>(fx.params[1].y, fx.params[1].z, fx.params[1].w);
    let streaks = fx.params[2].x;
    let grain = fx.params[2].y;
    let px = uv * size;
    let aspect = size.x / size.y;
    var c = base_colour();
    let sun = clamp((day() - 0.25) / 0.583, 0.0, 1.0);
    let height = sin(3.1415927 * sun);
    let daylight = sstep(0.0, 0.2, height) * (1.0 - 0.45 * rain());
    let across = mix(0.82, 0.18, sun);
    let slant = (sun - 0.5) * 0.9;
    let width = 0.22 + 0.22 * (1.0 - height);
    let local = vec2<f32>((uv.x - across - slant * (uv.y - 0.5)) / width, (uv.y - 0.5) / 0.64);
    let soft = 0.03 + 0.05 * (1.0 - height);
    let inside = (1.0 - sstep(0.5 - soft, 0.5 + soft, abs(local.x)))
        * (1.0 - sstep(0.5 - soft, 0.5 + soft, abs(local.y)));
    let bar = max(1.0 - sstep(0.02, 0.02 + soft * 0.6, abs(local.x)),
        1.0 - sstep(0.02, 0.02 + soft * 0.6, abs(local.y)));
    var light = inside * (1.0 - 0.85 * bar);
    let column = floor(px.x / 7.0);
    let lane = bg_hash(vec2<f32>(column, floor(column / 64.0) + 3.0));
    if specks() && lane < 0.4 {
        let s = fract(uv.y * 1.3 - t * (0.08 + 0.12 * lane) + lane * 5.0);
        let drop = sstep(0.0, 0.03, s) * (1.0 - sstep(0.03, 0.25, s));
        light = light * (1.0 - rain() * streaks * drop);
    }
    c = c * (1.0 - shade * 0.3 * daylight * (1.0 - light));
    c = mix(c, light_colour, strength * light * daylight);
    let lamp_on = 1.0 - sstep(0.0, 0.2, height);
    let from_lamp = vec2<f32>((uv.x - 0.88) * aspect, uv.y - 0.9);
    let pool = 1.0 - sstep(0.0, 1.1, length(from_lamp));
    c = c * (1.0 - shade * lamp_on * (1.0 - pool));
    c = mix(c, lamp, strength * pool * pool * lamp_on);
    if !specks() {
        return c;
    }
    let fibre = bg_hash(floor(px / 2.0)) - 0.5;
    return c * (1.0 + grain * fibre);
}
"#;

const LAVA: &str = r#"
fn background(uv: vec2<f32>, size: vec2<f32>, time: f32) -> vec3<f32> {
    let blob = vec3<f32>(fx.params[0].x, fx.params[0].y, fx.params[0].z);
    let glow = vec3<f32>(fx.params[0].w, fx.params[1].x, fx.params[1].y);
    let radius = fx.params[1].z;
    let speed = fx.params[1].w;
    let beams = fx.params[2].x;
    let shag = fx.params[2].y;
    let px = uv * size;
    let t = time * speed;
    let aspect = size.x / size.y;
    let p = vec2<f32>(uv.x * aspect, uv.y);
    var field = 0.0;
    for (var i: i32 = 0; i < 6; i += 1) {
        let k = f32(i);
        let centre = vec2<f32>(aspect * (0.5 + 0.42 * sin(t * (0.010 + 0.004 * k) + k * 1.7)),
            0.5 + 0.4 * sin(t * (0.016 + 0.003 * k) + k * 2.9));
        let d = p - centre;
        field += radius * radius / max(dot(d, d), 0.0001);
    }
    var c = base_colour();
    let body = sstep(0.85, 1.15, field);
    let lava = mix(glow, blob, sstep(1.0, 3.0, field));
    c = mix(c, glow, 0.22 * sstep(0.35, 1.0, field) * (1.0 - body));
    c = mix(c, lava, 0.9 * body);
    let a = uv.x * aspect * 0.7 + uv.y;
    let wave = 0.5 + 0.5 * sin(a * 7.0 + sin(a * 2.3) * 1.6 - t * 0.02);
    let wave2 = wave * wave;
    let wave4 = wave2 * wave2;
    let beam = wave4 * wave4;
    c = c + (vec3<f32>(1.0) - c) * beams * beam * (1.0 - 0.6 * uv.y);
    if !specks() {
        return c;
    }
    let pile = bg_hash(floor(px / 3.0)) - 0.5;
    return c * (1.0 + shag * pile);
}
"#;

const KINTSUGI: &str = r#"
fn background(uv: vec2<f32>, size: vec2<f32>, time: f32) -> vec3<f32> {
    let gold = vec3<f32>(fx.params[0].x, fx.params[0].y, fx.params[0].z);
    let amber = vec3<f32>(fx.params[0].w, fx.params[1].x, fx.params[1].y);
    let scale = fx.params[1].z;
    let vein = fx.params[1].w;
    let sheen = fx.params[2].x;
    let dust = fx.params[2].y;
    let speed = fx.params[2].z;
    let px = uv * size;
    let t = time * speed;
    let aspect = size.x / size.y;
    let p = vec2<f32>(uv.x * aspect, uv.y) * scale;
    var c = base_colour();

    let glaze = 0.6 * bg_noise(p * 0.85 + vec2<f32>(4.0, 9.0))
        + 0.4 * bg_noise(p * 1.9 + vec2<f32>(17.0, 5.0));
    let rake = 0.5 + 0.5 * sin((uv.x * 1.6 + uv.y * 1.1) * 3.1415927 - t * 0.06);
    let sheen_lift = sheen * (0.45 * glaze + 0.55 * rake * rake);
    c = mix(c, amber, sheen_lift * 0.32);

    if !specks() {
        return c;
    }

    let warp = vec2<f32>(
        bg_noise(p * 1.85 + vec2<f32>(3.1, 7.4)),
        bg_noise(p * 1.85 + vec2<f32>(19.3, 11.7))
    ) - vec2<f32>(0.5);
    let micro = vec2<f32>(
        bg_noise(p * 6.2 + vec2<f32>(13.0, 2.0)),
        bg_noise(p * 6.2 + vec2<f32>(5.0, 29.0))
    ) - vec2<f32>(0.5);
    let q = p + warp * 0.42 + micro * 0.055 + vec2<f32>(16.0, 16.0);
    let cell_base = floor(q);
    let frac_q = q - cell_base;

    var md = 8.0;
    var mr = vec2<f32>(0.0);
    var shard_id = 0.0;
    for (var oy: i32 = 0; oy < 3; oy += 1) {
        let fy = f32(oy) - 1.0;
        for (var ox: i32 = 0; ox < 3; ox += 1) {
            let fx_o = f32(ox) - 1.0;
            let cell = cell_base + vec2<f32>(fx_o, fy);
            let feat = vec2<f32>(
                0.18 + 0.64 * bg_hash(cell + vec2<f32>(11.0, 3.0)),
                0.18 + 0.64 * bg_hash(cell + vec2<f32>(5.0, 17.0))
            );
            let r = vec2<f32>(fx_o, fy) + feat - frac_q;
            let d = dot(r, r);
            if d < md {
                md = d;
                mr = r;
                shard_id = bg_hash(cell + vec2<f32>(23.0, 31.0));
            }
        }
    }

    var edge = 8.0;
    for (var oy: i32 = 0; oy < 3; oy += 1) {
        let fy = f32(oy) - 1.0;
        for (var ox: i32 = 0; ox < 3; ox += 1) {
            let fx_o = f32(ox) - 1.0;
            let cell = cell_base + vec2<f32>(fx_o, fy);
            let feat = vec2<f32>(
                0.18 + 0.64 * bg_hash(cell + vec2<f32>(11.0, 3.0)),
                0.18 + 0.64 * bg_hash(cell + vec2<f32>(5.0, 17.0))
            );
            let r = vec2<f32>(fx_o, fy) + feat - frac_q;
            let diff = r - mr;
            let d2 = dot(diff, diff);
            if d2 > 0.0001 {
                let dist = dot(0.5 * (mr + r), diff / sqrt(d2));
                edge = min(edge, dist);
            }
        }
    }
    edge = max(edge, 0.0);

    let w = vein;
    c = c * (1.0 + (shard_id - 0.5) * 0.22 * sstep(0.0, w * 2.0, edge));

    let bevel = 1.0 - sstep(w * 0.6, w * 3.4, edge);
    c = c * (1.0 - 0.55 * bevel);

    let collar = 1.0 - sstep(w * 0.4, w * 1.95, edge);
    let core = 1.0 - sstep(0.0, w * 0.92, edge);
    let halo = exp(-edge / max(w * 2.8, 0.01));

    let hammer = 0.78 + 0.32 * bg_noise(p * 16.0 + vec2<f32>(7.0, 19.0));
    let glint_wave = 0.5 + 0.5 * sin(uv.x * 4.2 + uv.y * 2.4 - t * 0.24 + glaze * 2.4);
    let glint2 = glint_wave * glint_wave;
    let glint = glint2 * glint2;
    let bright_gold = mix(gold, vec3<f32>(1.0, 0.96, 0.84), 0.58 * glint);
    let vein_col = mix(amber, bright_gold * hammer, core);

    c = mix(c, amber, 0.28 * halo);
    c = mix(c, vein_col, clamp(collar * 0.82 + core * 0.95, 0.0, 1.0));

    if shard_id > 0.56 {
        let sp = vec2<f32>(p.x * 0.8 - p.y * 0.6, p.x * 0.6 + p.y * 0.8) * 1.75
            + warp * 0.35 + vec2<f32>(41.0, 29.0);
        let sb = floor(sp);
        let sf = sp - sb;
        var f1 = 8.0;
        var f2 = 8.0;
        for (var oy: i32 = 0; oy < 3; oy += 1) {
            let fy = f32(oy) - 1.0;
            for (var ox: i32 = 0; ox < 3; ox += 1) {
                let fx_o = f32(ox) - 1.0;
                let cell = sb + vec2<f32>(fx_o, fy);
                let r = vec2<f32>(fx_o, fy) + vec2<f32>(
                    0.16 + 0.68 * bg_hash(cell + vec2<f32>(17.0, 7.0)),
                    0.16 + 0.68 * bg_hash(cell + vec2<f32>(29.0, 13.0))
                ) - sf;
                let d = dot(r, r);
                if d < f1 {
                    f2 = f1;
                    f1 = d;
                } else if d < f2 {
                    f2 = d;
                }
            }
        }
        let fdiff = sqrt(f2) - sqrt(f1);
        let h_mask = sstep(0.56, 0.70, shard_id) * sstep(w * 1.1, w * 3.0, edge);
        let hairline = (1.0 - sstep(0.0, 0.030, fdiff)) * h_mask * (0.42 + 0.58 * exp(-edge * 2.8));
        c = mix(c, mix(amber, bright_gold, 0.55), hairline * 0.48);
    }

    let dcell = 44.0;
    let dp = px / dcell;
    let dhome = floor(dp);
    let near_vein = exp(-edge * 4.5);
    if bg_hash(dhome + vec2<f32>(43.0, 19.0)) < dust {
        let dat = vec2<f32>(
            0.25 + 0.5 * bg_hash(dhome + vec2<f32>(11.0, 5.0)),
            0.25 + 0.5 * bg_hash(dhome + vec2<f32>(7.0, 23.0))
        );
        let drad = 0.9 + 1.1 * bg_hash(dhome + vec2<f32>(29.0, 13.0));
        let dd = length((dp - dhome - dat) * dcell);
        let dglow = 1.0 - sstep(0.0, drad, dd);
        let dphase = 6.2831853 * bg_hash(dhome + vec2<f32>(3.0, 47.0));
        let dpace = 0.35 + 0.75 * bg_hash(dhome + vec2<f32>(53.0, 11.0));
        let dshine = 0.35 + 0.65 * (0.5 + 0.5 * sin(t * dpace + dphase));
        c = mix(c, bright_gold, dglow * dshine * (0.35 + 0.65 * near_vein));
    }
    return c;
}
"#;

const LAGOON: &str = r#"
fn background(uv: vec2<f32>, size: vec2<f32>, time: f32) -> vec3<f32> {
    let u = uv.x;
    let y = uv.y;
    let aspect = size.x / size.y;
    let x = (u - 0.618) * aspect;
    let radius = 0.178 * min(aspect, 1.0);
    // Ground samples use the height of the appearance reference display.
    let pixel = 1.0 / select(1080.0, size.y, specks());
    let base = base_colour();
    let sky = fx.params[0].xyz;
    let haze = vec3<f32>(fx.params[0].w, fx.params[1].xy);
    let sun = vec3<f32>(fx.params[1].zw, fx.params[2].x);
    let depth = y - 0.61;
    if (depth > 0.0) {
        let t = time * fx.params[2].y;
        let row = depth * 270.0 / (1.0 + 3.0 * depth);
        let wave = bg_noise(vec2<f32>(x * 16.0 + sin(t * 0.63 + row) * 0.45, row));
        let crest = bg_noise(vec2<f32>(x * 29.0 - 1.2 * wave, row * 2.3 + 0.24 * sin(t + x)));
        let reach = abs(x + (wave - 0.5) * (0.09 + depth)) / radius;
        let shine = 1.0 - sstep(0.04, 1.0 + depth, reach);
        let band = sstep(0.44, 0.68, crest * 0.65 + wave * 0.35);
        var water = mix(sky, base, sstep(0.0, 0.42, depth) * 0.85);
        water = mix(water, haze, (0.08 + 0.24 * wave + 0.37 * shine) * (1.0 - 2.0 * depth));
        return mix(water, sun, shine * (0.18 + 0.82 * band) * (1.0 - 1.6 * depth));
    }

    let dy = y - (0.55 - radius * 0.84);
    let distance = length(vec2<f32>(x, dy));
    var colour = mix(base, sky, sstep(0.0, 0.42, y));
    colour = mix(colour, haze, sstep(0.23, 0.62, y));
    colour = mix(colour, sun, 0.32 * (1.0 - sstep(radius, radius * 2.35, distance)));
    let cell = uv * size / 54.0;
    let key = floor(cell);
    let light = bg_hash(key);
    if (specks() && light > 0.61) {
        let sx = fract(cell.x) - 0.2 - 0.6 * bg_hash(key + vec2<f32>(3.0, 0.0));
        let sy = fract(cell.y) - 0.2 - 0.6 * bg_hash(key + vec2<f32>(0.0, 1.0));
        let d = length(vec2<f32>(sx, sy));
        let core = 1.0 - sstep(0.0, 0.036, d);
        let halo = 0.16 * (1.0 - sstep(0.0, 0.115, d));
        var star = max(core, halo);
        if (light > 0.95) {
            let ray = min(abs(sx), abs(sy)) + 0.13 * d;
            star = max(star, 1.0 - sstep(0.0, 0.023, ray));
        }
        colour = mix(colour, vec3<f32>(1.0, 0.82, 0.71), star * light * (1.0 - sstep(0.16, 0.44, y)));
    }
    let ring = 1.0 - sstep(0.0, pixel * 1.6, abs(distance - 1.22 * radius));
    colour = mix(colour, sun, ring * 0.88);
    let v = dy / radius;
    let slit = -0.05 + 0.29 * sstep(-0.35, 0.85, v);
    let stripe = sstep(slit, slit + 0.045, abs(fract(v * 6.0) - 0.5));
    let disc = 1.0 - sstep(radius - pixel, radius + pixel, distance);
    let ink = mix(sun, haze, 0.96 * sstep(-0.94, 0.91, v));
    colour = mix(colour, ink, disc * stripe);

    if (y + pixel < 0.18) {
        return colour;
    }
    for (var i: i32 = 0; i < 3; i += 1) {
        let k = f32(i);
        let gap = abs(u - 0.618 + 0.07 * (k - 1.0));
        let ridge = bg_noise(vec2<f32>(u * (9.0 + k * 3.0), k * 8.0))
            + 0.24 * bg_noise(vec2<f32>(u * 43.0, k + 3.0));
        let shore = 0.57 + k * 0.055 - (0.23 + ridge * 0.35) * min(gap, 0.48) - 0.053 * ridge;
        let land = mix(sky, base, 0.23 + k * 0.38);
        let mist = 0.59 * (1.0 - k * 0.5) * sstep(shore, 0.68, y);
        colour = mix(colour, mix(land, haze, mist), sstep(shore - pixel, shore + pixel, y));
    }
    return colour;
}
"#;

const VITRAIL: &str = r#"
fn background(uv: vec2<f32>, size: vec2<f32>, time: f32) -> vec3<f32> {
    let sapphire = fx.params[0].xyz;
    let ruby = vec3<f32>(fx.params[0].w, fx.params[1].xy);
    let emerald = vec3<f32>(fx.params[1].zw, fx.params[2].x);
    let glow = fx.params[2].y;
    let speed = fx.params[2].z;
    let px = uv * size;
    let t = time * speed;
    let aspect = size.x / size.y;
    let pixel = 1.0 / select(1080.0, size.y, specks());
    let base = base_colour();
    let amethyst = mix(sapphire, ruby, 0.52);
    let amber = clamp(
        ruby * vec3<f32>(1.05, 0.72, 0.22) + emerald * vec3<f32>(0.45, 0.55, 0.08),
        vec3<f32>(0.0),
        vec3<f32>(1.0)
    );

    let dx = (uv.x - 0.58) * aspect;
    let dy = uv.y - 0.48;
    let r = length(vec2<f32>(dx, dy));
    let rose_r = 0.43 * min(aspect, 1.0);
    let inv_rose = 1.0 / max(rose_r, 0.001);
    let rn = r * inv_rose;
    let theta = select(0.0, atan2(dy, dx), r > 0.0001);
    let ang01 = fract((theta + 3.14159265) / 6.2831853 + 1.0);

    let gp = vec2<f32>(dx, dy) * inv_rose + vec2<f32>(20.0, 20.0);
    let ripple = 0.55 * bg_noise(gp * 6.5) + 0.45 * bg_noise(gp * 14.0);

    let lead_w = max(0.0115, pixel * inv_rose * 1.45);
    var came_d = 1.0;
    var colour_idx = 0.0;
    var rose_boost = 0.52;
    var pane_shade = 1.0;

    if (rn < 1.035) {
        rose_boost = 1.0;
        if (rn < 0.165) {
            let s6 = ang01 * 6.0;
            let sec6 = floor(s6);
            let f6 = s6 - sec6;
            let d_rad6 = min(f6, 1.0 - f6) * 1.04719755 * rn;
            came_d = min(abs(rn - 0.165), abs(rn - 0.058));
            if (rn >= 0.058) {
                came_d = min(came_d, d_rad6);
                colour_idx = sec6 * 2.0 + 3.0;
                pane_shade = 0.96;
            } else {
                colour_idx = 4.0;
                pane_shade = 1.08;
            }
        } else if (rn < 0.45) {
            let s12 = ang01 * 12.0;
            let sec12 = floor(s12);
            let f12 = s12 - sec12;
            let tip = abs(f12 - 0.5) * 2.0;
            let arch1 = 0.445 - 0.062 * tip * tip;
            let d_rad12 = min(f12, 1.0 - f12) * 0.52359878 * rn;
            came_d = min(abs(rn - 0.165), abs(rn - 0.45));
            came_d = min(came_d, min(d_rad12, abs(rn - arch1)));
            if (rn < arch1) {
                colour_idx = sec12;
                pane_shade = 0.95;
            } else {
                colour_idx = sec12 + 4.0;
                pane_shade = 0.84;
            }
        } else if (rn < 0.78) {
            let s24_raw = ang01 * 24.0 + 0.5;
            let sec24_unwrapped = floor(s24_raw);
            let f24 = s24_raw - sec24_unwrapped;
            let sec24 = sd_mod(sec24_unwrapped, 24.0);
            let tip = abs(f24 - 0.5) * 2.0;
            let arch2 = 0.775 - 0.068 * tip * tip;
            let mid2 = 0.61 + 0.022 * cos(f24 * 6.2831853);
            let d_rad24 = min(f24, 1.0 - f24) * 0.26179939 * rn;
            came_d = min(abs(rn - 0.45), abs(rn - 0.78));
            came_d = min(came_d, min(d_rad24, min(abs(rn - arch2), abs(rn - mid2))));
            if (rn < mid2) {
                colour_idx = sec24 + 1.0;
                pane_shade = 0.92;
            } else if (rn < arch2) {
                colour_idx = sec24 * 2.0;
                pane_shade = 0.98;
            } else {
                colour_idx = sec24 + 2.0;
                pane_shade = 0.80;
            }
        } else if (rn < 0.992) {
            let s24 = ang01 * 24.0;
            let sec24 = floor(s24);
            let f24 = s24 - sec24;
            let oc_dr = rn - 0.886;
            let oc_da = (f24 - 0.5) * 0.26179939 * 0.886;
            let oc_d = length(vec2<f32>(oc_dr, oc_da));
            let d_rad24 = min(f24, 1.0 - f24) * 0.26179939 * rn;
            came_d = min(abs(rn - 0.78), abs(rn - 0.992));
            came_d = min(came_d, abs(oc_d - 0.072));
            if (oc_d < 0.072) {
                colour_idx = sec24 + 3.0;
                pane_shade = 1.02;
            } else {
                came_d = min(came_d, d_rad24);
                colour_idx = 0.0;
                pane_shade = 0.62;
            }
        } else {
            came_d = 0.0;
            colour_idx = 0.0;
            pane_shade = 0.25;
        }
    } else {
        let qscale = 4.2;
        let q = vec2<f32>(dx + dy, dx - dy) * inv_rose * qscale + vec2<f32>(32.0, 32.0);
        let qcell = floor(q);
        let qf = q - qcell;
        let qedge = min(min(qf.x, 1.0 - qf.x), min(qf.y, 1.0 - qf.y)) / qscale;
        let mullion1 = abs(abs(dx) * inv_rose - 1.18);
        let mullion2 = abs(abs(dx) * inv_rose - 1.72);
        came_d = min(abs(rn - 1.035), min(qedge, min(mullion1, mullion2)));
        let qh = bg_hash(qcell + vec2<f32>(7.0, 19.0));
        colour_idx = floor(qh * 5.0);
        let dist_fade = 0.36 + 0.44 * exp(-(rn - 1.035) * 1.15);
        let left_calm = mix(0.68, 1.0, sstep(0.05, 0.34, uv.x));
        pane_shade = dist_fade * left_calm * (0.78 + 0.30 * bg_hash(qcell + vec2<f32>(29.0, 11.0)));
        rose_boost = 0.38 + 0.32 * exp(-(rn - 1.035) * 1.3);
    }

    let bucket = sd_mod(colour_idx, 5.0);
    var jewel = sapphire;
    if (bucket < 0.5) {
        jewel = sapphire;
    } else if (bucket < 1.5) {
        jewel = amethyst;
    } else if (bucket < 2.5) {
        jewel = emerald;
    } else if (bucket < 3.5) {
        jewel = ruby;
    } else {
        jewel = amber;
    }

    let sun_angle = 0.52 + (day() - 0.5) * 0.95;
    let beam_axis = dx * cos(sun_angle) + dy * sin(sun_angle);
    let s1 = 0.5 + 0.5 * sin(beam_axis * 7.2 - t * 0.16 + ripple * 1.35);
    let s2 = 0.5 + 0.5 * sin(beam_axis * 13.5 + t * 0.09 - dy * 2.1);
    let s1_sq = s1 * s1;
    let shaft = s1_sq * s1 * (0.65 + 0.35 * s2) * (1.0 - 0.42 * rain());

    let gr1 = 0.5 + 0.5 * sin(theta * 12.0 - t * 0.11 + sun_angle * 1.8);
    let gr2 = 0.5 + 0.5 * sin(theta * 6.0 + t * 0.07 - sun_angle * 1.1);
    let god_rays = gr1 * gr1 * (0.55 + 0.45 * gr2)
        * sstep(0.06, 0.30, rn)
        * exp(-rn * 0.55)
        * (1.0 - 0.55 * rain());
    let combined_shaft = clamp(shaft + god_rays * 0.52, 0.0, 1.0);

    let day_arc = sin(clamp((day() - 0.18) / 0.64, 0.0, 1.0) * 3.14159265);
    let beam_tint = mix(
        mix(sapphire, amethyst, 0.42),
        mix(amber, vec3<f32>(0.95, 0.96, 1.0), 0.45),
        day_arc
    );

    let pane_bevel = sstep(lead_w * 0.85, lead_w * 3.4, came_d);
    let rim_catch = exp(-abs(came_d - lead_w * 1.55) / max(lead_w * 0.95, 0.004));

    let glass_amount = glow
        * pane_shade
        * (0.56 + 0.44 * combined_shaft)
        * (0.76 + 0.24 * ripple)
        * (0.62 + 0.38 * pane_bevel);
    var c = mix(base, jewel, clamp(glass_amount, 0.0, 0.72));

    let caustic_lift = glow
        * (0.24 * shaft * rose_boost + 0.22 * god_rays)
        * (0.55 * pane_bevel + 0.45 * rim_catch);
    c = mix(c, beam_tint, clamp(caustic_lift, 0.0, 0.19));

    let came = 1.0 - sstep(lead_w * 0.52, lead_w * 1.18, came_d);
    let ridge = 1.0 - sstep(0.0, lead_w * 0.40, came_d);
    let lead_col = base * 0.24 + vec3<f32>(0.045, 0.055, 0.085) * ridge;
    c = mix(c, lead_col, came * 0.92);

    if (!specks()) {
        return c;
    }

    let gcell = 38.0;
    let gpos = px / gcell;
    let ghome = floor(gpos);
    if (bg_hash(ghome + vec2<f32>(37.0, 13.0)) < 0.34) {
        let gat = vec2<f32>(
            0.22 + 0.56 * bg_hash(ghome + vec2<f32>(11.0, 5.0)),
            0.22 + 0.56 * bg_hash(ghome + vec2<f32>(7.0, 23.0))
        );
        let grad = 1.0 + 1.3 * bg_hash(ghome + vec2<f32>(29.0, 17.0));
        let gd = length((gpos - ghome - gat) * gcell);
        let gglow = 1.0 - sstep(0.0, grad, gd);
        let gphase = 6.2831853 * bg_hash(ghome + vec2<f32>(3.0, 41.0));
        let gpace = 0.4 + 0.8 * bg_hash(ghome + vec2<f32>(53.0, 11.0));
        let gshine = 0.25 + 0.75 * (0.5 + 0.5 * sin(t * gpace + gphase));
        let glint_col = mix(jewel, vec3<f32>(0.95, 0.97, 1.0), 0.65);
        c = mix(c, glint_col, gglow * gshine * (0.20 + 0.80 * rim_catch) * rose_boost * 0.65);
    }

    if (rain() > 0.5) {
        let col_i = floor(px.x / 9.0);
        let lane = bg_hash(vec2<f32>(col_i, floor(col_i / 64.0) + 11.0));
        if (lane < 0.36) {
            let s = fract(uv.y * 1.4 - t * (0.10 + 0.14 * lane) + lane * 7.0);
            let drop = sstep(0.0, 0.025, s) * (1.0 - sstep(0.025, 0.22, s));
            c = mix(c, vec3<f32>(0.75, 0.86, 1.0), drop * 0.14 * (1.0 - came));
        }
    }

    return c;
}
"#;

pub(super) fn wgsl(effect: BuiltinEffect) -> String {
    let body = match effect {
        BuiltinEffect::Starfield => STARFIELD,
        BuiltinEffect::DeskLight => DESK_LIGHT,
        BuiltinEffect::Lava => LAVA,
        BuiltinEffect::Lagoon => LAGOON,
        BuiltinEffect::Kintsugi => KINTSUGI,
        BuiltinEffect::Vitrail => VITRAIL,
        other => unreachable!("{} is no living background", other.name()),
    };
    format!("{MAIN}{body}")
}

fn hash(cell: [f32; 2]) -> f32 {
    let x = sd_mod(cell[0], 64.0);
    let n = sd_mod(x * 37.0 + cell[1] * 101.0 + 7.0, 251.0);
    sd_mod(n * n + x * 13.0 + cell[1] * 7.0, 257.0) / 257.0
}

fn noise(p: [f32; 2]) -> f32 {
    let cell = [p[0].floor(), p[1].floor()];
    let f = [p[0] - cell[0], p[1] - cell[1]];
    let w = [
        f[0] * f[0] * (3.0 - 2.0 * f[0]),
        f[1] * f[1] * (3.0 - 2.0 * f[1]),
    ];
    let a = hash(cell);
    let b = hash([cell[0] + 1.0, cell[1]]);
    let c = hash([cell[0], cell[1] + 1.0]);
    let d = hash([cell[0] + 1.0, cell[1] + 1.0]);
    mix(mix(a, b, w[0]), mix(c, d, w[0]), w[1])
}

fn colour_at(v: &[f32; 16], at: usize) -> [f32; 3] {
    [v[at], v[at + 1], v[at + 2]]
}

/// What `effect`'s background draws at `uv` of a display of `size` at
/// `t` seconds, its specks too or not: the WGSL `background`, clamped as it
/// is stored.
pub(crate) fn draw(
    effect: BuiltinEffect,
    v: &[f32; 16],
    uv: [f32; 2],
    size: [f32; 2],
    t: f32,
    specks: bool,
) -> [f32; 3] {
    let base = colour_at(v, 11);
    let (day, rain) = (v[14], v[15]);
    let px = [uv[0] * size[0], uv[1] * size[1]];
    let drawn = match effect {
        BuiltinEffect::Starfield => {
            let (density, drift_speed, twinkle) = (v[0], v[1], v[2]);
            let (star, nebula) = (colour_at(v, 3), colour_at(v, 6));
            let (nebula_strength, horizon_strength) = (v[9], v[10]);
            let mut c = base;
            let q = [px[0] / size[1] * 2.5, uv[1] * 2.5];
            let drift = glsl_mod(t * 0.004, 64.0);
            let n = 0.6 * noise([q[0] + drift, q[1]])
                + 0.4 * noise([q[0] * 2.0 - drift * 2.0, q[1] * 2.0]);
            c = mix3(c, nebula, nebula_strength * sstep(0.45, 0.9, n));
            for index in (0..3_u8).filter(|_| specks) {
                let layer = f32::from(index);
                let cell = 64.0 - 18.0 * layer;
                let speed = drift_speed / (1.0 + layer * 1.5);
                let p = [
                    (px[0] + glsl_mod(t * speed, 64.0 * cell)) / cell,
                    px[1] / cell,
                ];
                let home = [p[0].floor(), p[1].floor()];
                let key = [home[0], home[1] + 97.0 * layer];
                if hash(key) < density {
                    let at = [
                        0.25 + 0.5 * hash([key[0] + 11.0, key[1] + 3.0]),
                        0.25 + 0.5 * hash([key[0] + 5.0, key[1] + 17.0]),
                    ];
                    let radius =
                        (1.2 + 1.3 * hash([key[0] + 23.0, key[1] + 29.0])) * (1.0 - 0.25 * layer);
                    let dx = (p[0] - home[0] - at[0]) * cell;
                    let dy = (p[1] - home[1] - at[1]) * cell;
                    let d = (dx * dx + dy * dy).sqrt();
                    let glow = 1.0 - sstep(0.0, radius, d);
                    let phase = std::f32::consts::TAU * hash([key[0] + 41.0, key[1] + 7.0]);
                    let pace = 0.4 + 0.8 * hash([key[0] + 2.0, key[1] + 59.0]);
                    let shine = 1.0 - twinkle * 0.5 * (1.0 + (t * pace + phase).sin());
                    c = mix3(c, star, glow * shine * (1.0 - 0.3 * layer));
                }
            }
            let horizon = 0.7;
            if specks && uv[1] > horizon {
                let depth = (uv[1] - horizon) / (1.0 - horizon);
                let z = 1.0 / depth.max(0.03);
                let rows = (fract(z * 0.6 - t * 0.04) - 0.5).abs();
                let row_width = (0.9 * z * z / ((1.0 - horizon) * size[1])).min(0.5);
                let across = (uv[0] - 0.5) * size[0] / size[1] * z * 1.2;
                let columns = (fract(across) - 0.5).abs();
                let column_width = (1.8 * z / size[1]).min(0.5);
                let line = (1.0 - sstep(0.0, row_width, 0.5 - rows))
                    .max(1.0 - sstep(0.0, column_width, 0.5 - columns));
                c = mix3(c, star, horizon_strength * line * sstep(0.0, 0.6, depth));
            }
            mix3(
                c,
                star,
                horizon_strength * 0.35 * (-(uv[1] - horizon).abs() * 60.0).exp(),
            )
        }
        BuiltinEffect::DeskLight => {
            let light_colour = colour_at(v, 0);
            let (strength, shade) = (v[3], v[4]);
            let lamp = colour_at(v, 5);
            let (streaks, grain) = (v[8], v[9]);
            let aspect = size[0] / size[1];
            let mut c = base;
            let sun = ((day - 0.25) / 0.583).clamp(0.0, 1.0);
            let height = (std::f32::consts::PI * sun).sin();
            let daylight = sstep(0.0, 0.2, height) * (1.0 - 0.45 * rain);
            let across = mix(0.82, 0.18, sun);
            let slant = (sun - 0.5) * 0.9;
            let width = 0.22 + 0.22 * (1.0 - height);
            let local = [
                (uv[0] - across - slant * (uv[1] - 0.5)) / width,
                (uv[1] - 0.5) / 0.64,
            ];
            let soft = 0.03 + 0.05 * (1.0 - height);
            let inside = (1.0 - sstep(0.5 - soft, 0.5 + soft, local[0].abs()))
                * (1.0 - sstep(0.5 - soft, 0.5 + soft, local[1].abs()));
            let bar = (1.0 - sstep(0.02, 0.02 + soft * 0.6, local[0].abs()))
                .max(1.0 - sstep(0.02, 0.02 + soft * 0.6, local[1].abs()));
            let mut light = inside * (1.0 - 0.85 * bar);
            let column = (px[0] / 7.0).floor();
            let lane = hash([column, (column / 64.0).floor() + 3.0]);
            if specks && lane < 0.4 {
                let s = fract(uv[1] * 1.3 - t * (0.08 + 0.12 * lane) + lane * 5.0);
                let drop = sstep(0.0, 0.03, s) * (1.0 - sstep(0.03, 0.25, s));
                light *= 1.0 - rain * streaks * drop;
            }
            c = c.map(|channel| channel * (1.0 - shade * 0.3 * daylight * (1.0 - light)));
            c = mix3(c, light_colour, strength * light * daylight);
            let lamp_on = 1.0 - sstep(0.0, 0.2, height);
            let fx = (uv[0] - 0.88) * aspect;
            let fy = uv[1] - 0.9;
            let pool = 1.0 - sstep(0.0, 1.1, (fx * fx + fy * fy).sqrt());
            c = c.map(|channel| channel * (1.0 - shade * lamp_on * (1.0 - pool)));
            c = mix3(c, lamp, strength * pool * pool * lamp_on);
            if !specks {
                return c.map(|channel| channel.clamp(0.0, 1.0));
            }
            let fibre = hash([(px[0] / 2.0).floor(), (px[1] / 2.0).floor()]) - 0.5;
            c.map(|channel| channel * (1.0 + grain * fibre))
        }
        BuiltinEffect::Lava => {
            let (blob, glow) = (colour_at(v, 0), colour_at(v, 3));
            let (radius, speed, beams, shag) = (v[6], v[7], v[8], v[9]);
            let t = t * speed;
            let aspect = size[0] / size[1];
            let p = [uv[0] * aspect, uv[1]];
            let mut field = 0.0;
            for index in 0..6_u8 {
                let k = f32::from(index);
                let centre = [
                    aspect * (0.5 + 0.42 * (t * (0.010 + 0.004 * k) + k * 1.7).sin()),
                    0.5 + 0.4 * (t * (0.016 + 0.003 * k) + k * 2.9).sin(),
                ];
                let d = [p[0] - centre[0], p[1] - centre[1]];
                field += radius * radius / (d[0] * d[0] + d[1] * d[1]).max(0.0001);
            }
            let mut c = base;
            let body = sstep(0.85, 1.15, field);
            let lava = mix3(glow, blob, sstep(1.0, 3.0, field));
            c = mix3(c, glow, 0.22 * sstep(0.35, 1.0, field) * (1.0 - body));
            c = mix3(c, lava, 0.9 * body);
            let a = uv[0] * aspect * 0.7 + uv[1];
            let wave = 0.5 + 0.5 * (a * 7.0 + (a * 2.3).sin() * 1.6 - t * 0.02).sin();
            let wave2 = wave * wave;
            let wave4 = wave2 * wave2;
            let beam = wave4 * wave4;
            c = c.map(|channel| channel + (1.0 - channel) * beams * beam * (1.0 - 0.6 * uv[1]));
            if !specks {
                return c.map(|channel| channel.clamp(0.0, 1.0));
            }
            let pile = hash([(px[0] / 3.0).floor(), (px[1] / 3.0).floor()]) - 0.5;
            c.map(|channel| channel * (1.0 + shag * pile))
        }
        BuiltinEffect::Kintsugi => {
            let (gold, amber) = (colour_at(v, 0), colour_at(v, 3));
            let (scale, vein, sheen, dust, speed) = (v[6], v[7], v[8], v[9], v[10]);
            let t = t * speed;
            let aspect = size[0] / size[1];
            let p = [uv[0] * aspect * scale, uv[1] * scale];
            let mut c = base;

            let glaze = 0.6 * noise([p[0] * 0.85 + 4.0, p[1] * 0.85 + 9.0])
                + 0.4 * noise([p[0] * 1.9 + 17.0, p[1] * 1.9 + 5.0]);
            let rake =
                0.5 + 0.5 * ((uv[0] * 1.6 + uv[1] * 1.1) * std::f32::consts::PI - t * 0.06).sin();
            let sheen_lift = sheen * (0.45 * glaze + 0.55 * rake * rake);
            c = mix3(c, amber, sheen_lift * 0.32);

            if !specks {
                return c.map(|channel| channel.clamp(0.0, 1.0));
            }

            let warp = [
                noise([p[0] * 1.85 + 3.1, p[1] * 1.85 + 7.4]) - 0.5,
                noise([p[0] * 1.85 + 19.3, p[1] * 1.85 + 11.7]) - 0.5,
            ];
            let micro = [
                noise([p[0] * 6.2 + 13.0, p[1] * 6.2 + 2.0]) - 0.5,
                noise([p[0] * 6.2 + 5.0, p[1] * 6.2 + 29.0]) - 0.5,
            ];
            let q = [
                p[0] + warp[0] * 0.42 + micro[0] * 0.055 + 16.0,
                p[1] + warp[1] * 0.42 + micro[1] * 0.055 + 16.0,
            ];
            let cell_base = [q[0].floor(), q[1].floor()];
            let frac_q = [q[0] - cell_base[0], q[1] - cell_base[1]];

            let mut md = 8.0_f32;
            let mut mr = [0.0_f32, 0.0_f32];
            let mut shard_id = 0.0_f32;
            for oy in 0..3_u8 {
                let fy = f32::from(oy) - 1.0;
                for ox in 0..3_u8 {
                    let fx_o = f32::from(ox) - 1.0;
                    let cell = [cell_base[0] + fx_o, cell_base[1] + fy];
                    let feat = [
                        0.18 + 0.64 * hash([cell[0] + 11.0, cell[1] + 3.0]),
                        0.18 + 0.64 * hash([cell[0] + 5.0, cell[1] + 17.0]),
                    ];
                    let r = [fx_o + feat[0] - frac_q[0], fy + feat[1] - frac_q[1]];
                    let d = r[0] * r[0] + r[1] * r[1];
                    if d < md {
                        md = d;
                        mr = r;
                        shard_id = hash([cell[0] + 23.0, cell[1] + 31.0]);
                    }
                }
            }

            let mut edge = 8.0_f32;
            for oy in 0..3_u8 {
                let fy = f32::from(oy) - 1.0;
                for ox in 0..3_u8 {
                    let fx_o = f32::from(ox) - 1.0;
                    let cell = [cell_base[0] + fx_o, cell_base[1] + fy];
                    let feat = [
                        0.18 + 0.64 * hash([cell[0] + 11.0, cell[1] + 3.0]),
                        0.18 + 0.64 * hash([cell[0] + 5.0, cell[1] + 17.0]),
                    ];
                    let r = [fx_o + feat[0] - frac_q[0], fy + feat[1] - frac_q[1]];
                    let diff = [r[0] - mr[0], r[1] - mr[1]];
                    let d2 = diff[0] * diff[0] + diff[1] * diff[1];
                    if d2 > 0.0001 {
                        let len = d2.sqrt();
                        let dist = 0.5 * (mr[0] + r[0]) * (diff[0] / len)
                            + 0.5 * (mr[1] + r[1]) * (diff[1] / len);
                        edge = edge.min(dist);
                    }
                }
            }
            edge = edge.max(0.0);

            let w = vein;
            let shard_scale = 1.0 + (shard_id - 0.5) * 0.22 * sstep(0.0, w * 2.0, edge);
            c = c.map(|ch| ch * shard_scale);

            let bevel = 1.0 - sstep(w * 0.6, w * 3.4, edge);
            c = c.map(|ch| ch * (1.0 - 0.55 * bevel));

            let collar = 1.0 - sstep(w * 0.4, w * 1.95, edge);
            let core = 1.0 - sstep(0.0, w * 0.92, edge);
            let halo = (-edge / (w * 2.8).max(0.01)).exp();

            let hammer = 0.78 + 0.32 * noise([p[0] * 16.0 + 7.0, p[1] * 16.0 + 19.0]);
            let glint_wave = 0.5 + 0.5 * (uv[0] * 4.2 + uv[1] * 2.4 - t * 0.24 + glaze * 2.4).sin();
            let glint2 = glint_wave * glint_wave;
            let glint = glint2 * glint2;
            let bright_gold = mix3(gold, [1.0, 0.96, 0.84], 0.58 * glint);
            let hammered = bright_gold.map(|ch| ch * hammer);
            let vein_col = mix3(amber, hammered, core);

            c = mix3(c, amber, 0.28 * halo);
            c = mix3(c, vein_col, (collar * 0.82 + core * 0.95).clamp(0.0, 1.0));

            if shard_id > 0.56 {
                let sp = [
                    (p[0] * 0.8 - p[1] * 0.6) * 1.75 + warp[0] * 0.35 + 41.0,
                    (p[0] * 0.6 + p[1] * 0.8) * 1.75 + warp[1] * 0.35 + 29.0,
                ];
                let sb = [sp[0].floor(), sp[1].floor()];
                let sf = [sp[0] - sb[0], sp[1] - sb[1]];
                let mut f1 = 8.0_f32;
                let mut f2 = 8.0_f32;
                for oy in 0..3_u8 {
                    let fy = f32::from(oy) - 1.0;
                    for ox in 0..3_u8 {
                        let fx_o = f32::from(ox) - 1.0;
                        let cell = [sb[0] + fx_o, sb[1] + fy];
                        let r = [
                            fx_o + 0.16 + 0.68 * hash([cell[0] + 17.0, cell[1] + 7.0]) - sf[0],
                            fy + 0.16 + 0.68 * hash([cell[0] + 29.0, cell[1] + 13.0]) - sf[1],
                        ];
                        let d = r[0] * r[0] + r[1] * r[1];
                        if d < f1 {
                            f2 = f1;
                            f1 = d;
                        } else if d < f2 {
                            f2 = d;
                        }
                    }
                }
                let fdiff = f2.sqrt() - f1.sqrt();
                let h_mask = sstep(0.56, 0.70, shard_id) * sstep(w * 1.1, w * 3.0, edge);
                let hairline =
                    (1.0 - sstep(0.0, 0.030, fdiff)) * h_mask * (0.42 + 0.58 * (-edge * 2.8).exp());
                c = mix3(c, mix3(amber, bright_gold, 0.55), hairline * 0.48);
            }

            let dcell = 44.0_f32;
            let dp = [px[0] / dcell, px[1] / dcell];
            let dhome = [dp[0].floor(), dp[1].floor()];
            let near_vein = (-edge * 4.5).exp();
            if hash([dhome[0] + 43.0, dhome[1] + 19.0]) < dust {
                let dat = [
                    0.25 + 0.5 * hash([dhome[0] + 11.0, dhome[1] + 5.0]),
                    0.25 + 0.5 * hash([dhome[0] + 7.0, dhome[1] + 23.0]),
                ];
                let drad = 0.9 + 1.1 * hash([dhome[0] + 29.0, dhome[1] + 13.0]);
                let dx = (dp[0] - dhome[0] - dat[0]) * dcell;
                let dy = (dp[1] - dhome[1] - dat[1]) * dcell;
                let dd = (dx * dx + dy * dy).sqrt();
                let dglow = 1.0 - sstep(0.0, drad, dd);
                let dphase = std::f32::consts::TAU * hash([dhome[0] + 3.0, dhome[1] + 47.0]);
                let dpace = 0.35 + 0.75 * hash([dhome[0] + 53.0, dhome[1] + 11.0]);
                let dshine = 0.35 + 0.65 * (0.5 + 0.5 * (t * dpace + dphase).sin());
                c = mix3(c, bright_gold, dglow * dshine * (0.35 + 0.65 * near_vein));
            }
            c
        }
        BuiltinEffect::Lagoon => living_background::lagoon(
            living_background::Point {
                uv,
                size,
                time: t,
                base,
                day,
                rain,
                specks,
            },
            colour_at(v, 0),
            colour_at(v, 3),
            colour_at(v, 6),
            v[9],
        ),
        BuiltinEffect::Vitrail => living_background::vitrail(
            living_background::Point {
                uv,
                size,
                time: t,
                base,
                day,
                rain,
                specks,
            },
            colour_at(v, 0),
            colour_at(v, 3),
            colour_at(v, 6),
            v[9],
            v[10],
        ),
        _ => base,
    };
    drawn.map(|channel| channel.clamp(0.0, 1.0))
}

/// The broker's sixteen parameters of `program`, as the shader reads them.
pub fn uniforms_of(program: &living_background::Program) -> [f32; 16] {
    program
        .parameters
        .map(|fixed| fixed as f32 / seeddesk_appearance::appearance::effect::FIXED_POINT)
}

/// The scene node that draws `spec` in `surroundings` over the display at
/// `display`: its clock held still where [`living_background::Program::moves`]
/// says it does not move.
pub fn background_node(
    spec: &Spec,
    surroundings: &Surroundings,
    display: RectF,
) -> Result<NodeKind, String> {
    node(spec, surroundings, display, false)
}

/// The same node drawing the ground alone, without its specks: what the
/// readability checker measures labels on the desktop against.
pub fn background_ground_node(
    spec: &Spec,
    surroundings: &Surroundings,
    display: RectF,
) -> Result<NodeKind, String> {
    node(spec, surroundings, display, true)
}

fn node(
    spec: &Spec,
    surroundings: &Surroundings,
    display: RectF,
    ground: bool,
) -> Result<NodeKind, String> {
    let program = living_background::program(spec, surroundings)?;
    let effect = BuiltinEffect::ALL
        .into_iter()
        .find(|effect| {
            effect.family() == super::EffectFamily::Background && effect.library_name() == spec.name
        })
        .ok_or_else(|| format!("no built-in living background is called {:?}", spec.name))?;
    Ok(NodeKind::MaterialPass {
        bounds: display,
        shader_id: match (ground, program.moves()) {
            (true, moves) => effect.ground_shader_id(!moves),
            (false, true) => effect.shader_id(),
            (false, false) => effect.still_shader_id(),
        },
        uniforms: uniforms_of(&program),
        inputs: Vec::new(),
        ping_pong_id: None,
        quality_cost: 0,
    })
}
