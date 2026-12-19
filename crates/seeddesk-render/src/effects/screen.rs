//! WGSL implementations of seeddesk-appearance/src/appearance/effect/ templates, one layer per pass
//! using the broker's uniform packing. Pass bounds cover the display, with uv relative to the
//! display and size in device pixels.

use seeddesk_appearance::appearance::effect::{self, Kind, Layer, Value};
use seeddesk_scene::{MaterialInput, NodeKind, RectF};

use super::{fract, mix, sd_mod, sstep, BuiltinEffect, Texels};

const MAIN: &str = r#"
// The screen where earlier passes left it, read no further out than its
// edge pixels' middles.
fn screen_at(uv: vec2<f32>) -> vec4<f32> {
    let size = fx.rect.zw;
    let at = clamp(uv, vec2<f32>(0.5) / size, vec2<f32>(1.0) - vec2<f32>(0.5) / size);
    return bilinear(fx.rect.xy + at * size - fx.source.zw, false);
}

@fragment
fn fs_effect(input: EffectOut) -> @location(0) vec4<f32> {
    let p = input.position.xy;
    if clipped(p) {
        discard;
    }
    let composed = source_texel(vec2<i32>(floor(p - fx.source.zw)));
    let size = fx.rect.zw;
    let uv = (p - fx.rect.xy) / size;
    let shown = clamp(layer(uv, size, fx.clock.x, composed), vec4<f32>(0.0), vec4<f32>(1.0));
    return written_straight(mix(composed, shown, clamp(fx.clock.z, 0.0, 1.0)));
}
"#;

const SCANLINES: &str = r#"
fn layer(uv: vec2<f32>, size: vec2<f32>, t: f32, colour: vec4<f32>) -> vec4<f32> {
    let strength = fx.params[0].x;
    let period = fx.params[0].y;
    let speed = fx.params[0].z;
    let row = floor(uv.y * size.y) + t * speed;
    let phase = fract(row / period);
    let dip = strength * (0.5 + 0.5 * cos(6.2831853 * phase));
    return vec4<f32>(colour.rgb * (1.0 - dip), colour.a);
}
"#;

const VIGNETTE: &str = r#"
fn layer(uv: vec2<f32>, size: vec2<f32>, t: f32, colour: vec4<f32>) -> vec4<f32> {
    let strength = fx.params[0].x;
    let radius = fx.params[0].y;
    let softness = fx.params[0].z;
    let shade_to = vec3<f32>(fx.params[0].w, fx.params[1].x, fx.params[1].y);
    let out_to_corner = length(uv * 2.0 - vec2<f32>(1.0)) * 0.70710678;
    let shade = strength * sstep(radius, radius + softness, out_to_corner);
    return vec4<f32>(mix(colour.rgb, shade_to, shade), colour.a);
}
"#;

const GRAIN: &str = r#"
fn grain_noise(cell: vec2<f32>, frame: f32) -> f32 {
    var a = sd_mod(cell.x, 1021.0);
    var b = sd_mod(cell.y, 1019.0);
    let g = sd_mod(frame, 1013.0);
    a = sd_mod(a * a + b + 17.0, 1009.0);
    b = sd_mod(b * b + a + 29.0, 1013.0);
    var v = sd_mod(a * b + g * 7.0, 1021.0);
    v = sd_mod(v * v + a + b, 1019.0);
    v = sd_mod(v * v + g, 1009.0);
    return v / 1008.0;
}

fn layer(uv: vec2<f32>, size: vec2<f32>, t: f32, colour: vec4<f32>) -> vec4<f32> {
    let strength = fx.params[0].x;
    let cell_size = fx.params[0].y;
    let speed = fx.params[0].z;
    let cell = floor(uv * size / cell_size);
    let frame = floor(t * speed);
    let grain = (grain_noise(cell, frame) - 0.5) * 2.0 * strength;
    return vec4<f32>(colour.rgb + vec3<f32>(grain), colour.a);
}
"#;

const ABERRATION: &str = r#"
fn layer(uv: vec2<f32>, size: vec2<f32>, t: f32, colour: vec4<f32>) -> vec4<f32> {
    let offset = fx.params[0].x;
    let shift = (uv * 2.0 - vec2<f32>(1.0)) * offset / size;
    let middle = screen_at(uv);
    return vec4<f32>(screen_at(uv + shift).r, middle.g, screen_at(uv - shift).b, middle.a);
}
"#;

const CRT: &str = r#"
fn bulge(uv: vec2<f32>) -> vec2<f32> {
    let curvature = fx.params[0].x;
    let centred = uv * 2.0 - vec2<f32>(1.0);
    let bent = centred * ((1.0 + curvature * dot(centred, centred)) / (1.0 + curvature));
    return bent * 0.5 + vec2<f32>(0.5);
}

fn layer(uv: vec2<f32>, size: vec2<f32>, t: f32, composed: vec4<f32>) -> vec4<f32> {
    let glow = fx.params[0].y;
    let at = bulge(uv);
    let beyond = max(abs(at - vec2<f32>(0.5)) - vec2<f32>(0.5), vec2<f32>(0.0)) * size;
    let shown = clamp(1.0 - length(beyond), 0.0, 1.0);
    let inside = clamp(at, vec2<f32>(0.5) / size, vec2<f32>(1.0) - vec2<f32>(0.5) / size);
    let reach = vec2<f32>(1.5) / size;
    let colour = screen_at(inside);
    let around = (screen_at(inside + vec2<f32>(reach.x, 0.0)) + screen_at(inside - vec2<f32>(reach.x, 0.0))
        + screen_at(inside + vec2<f32>(0.0, reach.y)) + screen_at(inside - vec2<f32>(0.0, reach.y))) * 0.25;
    return vec4<f32>((colour.rgb + glow * around.rgb * around.rgb) * shown, colour.a);
}
"#;

const SWEEP: &str = r#"
fn layer(uv: vec2<f32>, size: vec2<f32>, t: f32, colour: vec4<f32>) -> vec4<f32> {
    let strength = fx.params[0].x;
    let width = fx.params[0].y;
    let period = fx.params[0].z;
    let band_colour = vec3<f32>(fx.params[0].w, fx.params[1].x, fx.params[1].y);
    let point = uv * size;
    let along = (point.x + point.y) / (size.x + size.y);
    let travel = fract(t / period) * (1.0 + 2.0 * width) - width;
    let band = 1.0 - sstep(0.0, width, abs(along - travel));
    return vec4<f32>(mix(colour.rgb, band_colour, strength * band), colour.a);
}
"#;

const CATHEDRAL: &str = r#"
fn layer(uv: vec2<f32>, size: vec2<f32>, t: f32, colour: vec4<f32>) -> vec4<f32> {
    let strength = fx.params[0].x;
    let arch = fx.params[0].y;
    let filigree = fx.params[0].z;
    let shadow = vec3<f32>(fx.params[0].w, fx.params[1].x, fx.params[1].y);
    let gold = vec3<f32>(fx.params[1].z, fx.params[1].w, fx.params[2].x);
    let cx = abs(uv.x * 2.0 - 1.0);
    let cy = abs(uv.y * 2.0 - 1.0);
    let top_weight = 1.0 - sstep(0.0, 0.55, uv.y);
    let corner = (cx * cx) * (cy * cy) * (0.58 + 0.56 * top_weight);
    let edge_d = max(cx, cy);
    let perimeter = sstep(1.0 - arch * 0.45, 1.0, edge_d);
    let spandrel_lo = max(0.02, 0.55 - arch * 0.75);
    let spandrel = sstep(spandrel_lo, 1.0, corner);
    let shade = strength * clamp(0.45 * perimeter + 0.85 * spandrel, 0.0, 1.0);
    let rib_pos = max(0.08, 0.72 - arch * 0.65);
    let rib = (1.0 - sstep(0.0, 0.045, abs(corner - rib_pos))) * sstep(0.35, 0.85, edge_d);
    let cusp = 0.5 + 0.5 * cos(6.2831853 * (cx * 3.0 + cy * 3.0));
    let gate = clamp(strength * 6.0, 0.0, 1.0);
    let gilt = clamp(filigree * gate * (0.30 * rib + 0.06 * spandrel * cusp), 0.0, 0.16);
    let shaded = mix(colour.rgb, shadow, shade);
    return vec4<f32>(mix(shaded, gold, gilt), colour.a);
}
"#;

pub(super) fn wgsl(effect: BuiltinEffect) -> String {
    let layer = match effect {
        BuiltinEffect::Scanlines => SCANLINES,
        BuiltinEffect::Vignette => VIGNETTE,
        BuiltinEffect::Grain => GRAIN,
        BuiltinEffect::Aberration => ABERRATION,
        BuiltinEffect::Crt => CRT,
        BuiltinEffect::Sweep => SWEEP,
        BuiltinEffect::Cathedral => CATHEDRAL,
        other => unreachable!("{} is no screen effect", other.name()),
    };
    format!("{MAIN}{layer}")
}

pub(crate) struct ScreenPoint {
    pub uv: [f32; 2],
    pub size: [f32; 2],
    pub time: f32,
}

fn grain_noise(cell: [f32; 2], frame: f32) -> f32 {
    let mut a = sd_mod(cell[0], 1021.0);
    let mut b = sd_mod(cell[1], 1019.0);
    let g = sd_mod(frame, 1013.0);
    a = sd_mod(a * a + b + 17.0, 1009.0);
    b = sd_mod(b * b + a + 29.0, 1013.0);
    let mut v = sd_mod(a * b + g * 7.0, 1021.0);
    v = sd_mod(v * v + a + b, 1019.0);
    v = sd_mod(v * v + g, 1009.0);
    v / 1008.0
}

fn bulge(uv: [f32; 2], curvature: f32) -> [f32; 2] {
    let centred = [uv[0] * 2.0 - 1.0, uv[1] * 2.0 - 1.0];
    let factor =
        (1.0 + curvature * (centred[0] * centred[0] + centred[1] * centred[1])) / (1.0 + curvature);
    [
        centred[0] * factor * 0.5 + 0.5,
        centred[1] * factor * 0.5 + 0.5,
    ]
}

/// What `effect`'s layer draws at `point` over `composed`, reading the
/// screen through `screen`: the WGSL `layer`, unclamped.
pub(crate) fn layer(
    effect: BuiltinEffect,
    v: &[f32; 16],
    point: &ScreenPoint,
    composed: [f32; 4],
    screen: &dyn Fn([f32; 2]) -> [f32; 4],
) -> [f32; 4] {
    let ScreenPoint { uv, size, time: t } = *point;
    let c = composed;
    match effect {
        BuiltinEffect::Scanlines => {
            let (strength, period, speed) = (v[0], v[1], v[2]);
            let row = (uv[1] * size[1]).floor() + t * speed;
            let phase = fract(row / period);
            let dip = strength * (0.5 + 0.5 * (std::f32::consts::TAU * phase).cos());
            [
                c[0] * (1.0 - dip),
                c[1] * (1.0 - dip),
                c[2] * (1.0 - dip),
                c[3],
            ]
        }
        BuiltinEffect::Vignette => {
            let (strength, radius, softness) = (v[0], v[1], v[2]);
            let x = uv[0] * 2.0 - 1.0;
            let y = uv[1] * 2.0 - 1.0;
            let out_to_corner = (x * x + y * y).sqrt() * std::f32::consts::FRAC_1_SQRT_2;
            let shade = strength * sstep(radius, radius + softness, out_to_corner);
            [
                mix(c[0], v[3], shade),
                mix(c[1], v[4], shade),
                mix(c[2], v[5], shade),
                c[3],
            ]
        }
        BuiltinEffect::Grain => {
            let (strength, cell_size, speed) = (v[0], v[1], v[2]);
            let cell = [
                (uv[0] * size[0] / cell_size).floor(),
                (uv[1] * size[1] / cell_size).floor(),
            ];
            let frame = (t * speed).floor();
            let grain = (grain_noise(cell, frame) - 0.5) * 2.0 * strength;
            [c[0] + grain, c[1] + grain, c[2] + grain, c[3]]
        }
        BuiltinEffect::Aberration => {
            let offset = v[0];
            let shift = [
                (uv[0] * 2.0 - 1.0) * offset / size[0],
                (uv[1] * 2.0 - 1.0) * offset / size[1],
            ];
            let middle = screen(uv);
            let red = screen([uv[0] + shift[0], uv[1] + shift[1]])[0];
            let blue = screen([uv[0] - shift[0], uv[1] - shift[1]])[2];
            [red, middle[1], blue, middle[3]]
        }
        BuiltinEffect::Crt => {
            let (curvature, glow) = (v[0], v[1]);
            let at = bulge(uv, curvature);
            let beyond = [
                ((at[0] - 0.5).abs() - 0.5).max(0.0) * size[0],
                ((at[1] - 0.5).abs() - 0.5).max(0.0) * size[1],
            ];
            let shown =
                (1.0 - (beyond[0] * beyond[0] + beyond[1] * beyond[1]).sqrt()).clamp(0.0, 1.0);
            let inside = [
                at[0].clamp(0.5 / size[0], 1.0 - 0.5 / size[0]),
                at[1].clamp(0.5 / size[1], 1.0 - 0.5 / size[1]),
            ];
            let reach = [1.5 / size[0], 1.5 / size[1]];
            let colour = screen(inside);
            let taps = [
                screen([inside[0] + reach[0], inside[1]]),
                screen([inside[0] - reach[0], inside[1]]),
                screen([inside[0], inside[1] + reach[1]]),
                screen([inside[0], inside[1] - reach[1]]),
            ];
            let around =
                [0, 1, 2].map(|i| (((taps[0][i] + taps[1][i]) + taps[2][i]) + taps[3][i]) * 0.25);
            [
                (colour[0] + glow * around[0] * around[0]) * shown,
                (colour[1] + glow * around[1] * around[1]) * shown,
                (colour[2] + glow * around[2] * around[2]) * shown,
                colour[3],
            ]
        }
        BuiltinEffect::Sweep => {
            let (strength, width, period) = (v[0], v[1], v[2]);
            let along = (uv[0] * size[0] + uv[1] * size[1]) / (size[0] + size[1]);
            let travel = fract(t / period) * (1.0 + 2.0 * width) - width;
            let band = 1.0 - sstep(0.0, width, (along - travel).abs());
            [
                mix(c[0], v[3], strength * band),
                mix(c[1], v[4], strength * band),
                mix(c[2], v[5], strength * band),
                c[3],
            ]
        }
        BuiltinEffect::Cathedral => {
            let (strength, arch, filigree) = (v[0], v[1], v[2]);
            let cx = (uv[0] * 2.0 - 1.0).abs();
            let cy = (uv[1] * 2.0 - 1.0).abs();
            let top_weight = 1.0 - sstep(0.0, 0.55, uv[1]);
            let corner = (cx * cx) * (cy * cy) * (0.58 + 0.56 * top_weight);
            let edge_d = cx.max(cy);
            let perimeter = sstep(1.0 - arch * 0.45, 1.0, edge_d);
            let spandrel_lo = (0.55 - arch * 0.75).max(0.02);
            let spandrel = sstep(spandrel_lo, 1.0, corner);
            let shade = strength * (0.45 * perimeter + 0.85 * spandrel).clamp(0.0, 1.0);
            let rib_pos = (0.72 - arch * 0.65).max(0.08);
            let rib =
                (1.0 - sstep(0.0, 0.045, (corner - rib_pos).abs())) * sstep(0.35, 0.85, edge_d);
            let cusp = 0.5 + 0.5 * (std::f32::consts::TAU * (cx * 3.0 + cy * 3.0)).cos();
            let gate = (strength * 6.0).clamp(0.0, 1.0);
            let gilt = (filigree * gate * (0.30 * rib + 0.06 * spandrel * cusp)).clamp(0.0, 0.16);
            let shaded = [
                mix(c[0], v[3], shade),
                mix(c[1], v[4], shade),
                mix(c[2], v[5], shade),
            ];
            [
                mix(shaded[0], v[6], gilt),
                mix(shaded[1], v[7], gilt),
                mix(shaded[2], v[8], gilt),
                c[3],
            ]
        }
        _ => c,
    }
}

/// The screen at `uv` of a display at `rect` as `texels` (whose top left
/// stands at `origin`) holds it: the WGSL `screen_at`.
pub(crate) fn screen_at(
    texels: &Texels<'_>,
    rect: RectF,
    origin: [f32; 2],
    uv: [f32; 2],
) -> [f32; 4] {
    let size = [rect.width, rect.height];
    let at = [
        uv[0].clamp(0.5 / size[0], 1.0 - 0.5 / size[0]),
        uv[1].clamp(0.5 / size[1], 1.0 - 0.5 / size[1]),
    ];
    texels.bilinear(
        [
            rect.x + at[0] * size[0] - origin[0],
            rect.y + at[1] * size[1] - origin[1],
        ],
        false,
    )
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScreenPass {
    pub effect: BuiltinEffect,
    pub uniforms: [f32; 16],
    pub still: bool,
}

impl ScreenPass {
    pub fn node(&self, display: RectF) -> NodeKind {
        NodeKind::MaterialPass {
            bounds: display,
            shader_id: if self.still {
                self.effect.still_shader_id()
            } else {
                self.effect.shader_id()
            },
            uniforms: self.uniforms,
            inputs: vec![MaterialInput::Backdrop],
            ping_pong_id: None,
            quality_cost: 0,
        }
    }
}

/// The value the broker hands a shader for `value`: the nearest 1/1024.
fn fixed(value: f64) -> f32 {
    let fixed = (value * f64::from(effect::FIXED_POINT)).round();
    (fixed / f64::from(effect::FIXED_POINT)) as f32
}

/// The passes `layers` draw, held still and without the layers that only
/// move when `still` (under Reduce motion), as [`effect::program`] writes
/// them: each layer's parameters packed as the broker packs them.
pub fn screen_passes(layers: &[Layer], still: bool) -> Result<Vec<ScreenPass>, String> {
    effect::validate(layers)?;
    let mut passes = Vec::new();
    for layer in layers {
        let built = BuiltinEffect::ALL
            .into_iter()
            .find(|candidate| {
                candidate.family() == super::EffectFamily::Screen
                    && candidate.library_name() == layer.name
            })
            .ok_or_else(|| format!("no built-in screen effect is called {:?}", layer.name))?;
        if still && built.moving_only() {
            continue;
        }
        let definition = effect::LIBRARY
            .iter()
            .find(|definition| definition.name == layer.name)
            .ok_or_else(|| format!("the effect library has no {:?}", layer.name))?;
        let mut uniforms = [0.0; 16];
        let mut slot = 0;
        for parameter in definition.parameters {
            match (parameter.kind, layer.parameters.get(parameter.name)) {
                (Kind::Colour, Some(Value::Colour(colour))) => {
                    for channel in colour.rgb_channels() {
                        uniforms[slot] = fixed(f64::from(channel) / 255.0);
                        slot += 1;
                    }
                }
                (Kind::Number { .. } | Kind::Whole { .. }, Some(Value::Number(number))) => {
                    uniforms[slot] = fixed(*number);
                    slot += 1;
                }
                _ => return Err(format!("its {} is written wrongly", layer.name)),
            }
        }
        let moving = !still && effect::fastest_change(std::slice::from_ref(layer)) > 0.0;
        passes.push(ScreenPass {
            effect: built,
            uniforms,
            still: !moving,
        });
    }
    Ok(passes)
}

pub fn screen_effect_nodes(
    layers: &[Layer],
    still: bool,
    display: RectF,
) -> Result<Vec<NodeKind>, String> {
    Ok(screen_passes(layers, still)?
        .iter()
        .map(|pass| pass.node(display))
        .collect())
}
