//! Vitrail cathedral stained glass (`vitrail.glsl`): a twelve-petal Gothic
//! rose window set in leaded diamond-quarry glass, with hand-blown glass
//! ripples, sculpted dark lead cames, hour-driven sunbeams and twinkling
//! prismatic bevel glints.

use super::{colour_at, hash, mix3, noise, Definition, Point};
use crate::appearance::effect::{exact_mod, fract, smoothstep, Kind, Parameter, CHECKED_SIZE};

pub(super) const BACKGROUND: Definition = Definition {
    name: "vitrail",
    about: "Gothic cathedral rose window and diamond-quarry stained glass with shifting sunbeams and prismatic bevel glints.",
    parameters: &[
        Parameter {
            name: "sapphire",
            kind: Kind::Colour,
            reshapes: false,
        },
        // Venetian ruby stained glass (blended with sapphire for amethyst).
        Parameter {
            name: "ruby",
            kind: Kind::Colour,
            reshapes: false,
        },
        // Cathedral emerald stained glass (blended with ruby for honey amber).
        Parameter {
            name: "emerald",
            kind: Kind::Colour,
            reshapes: false,
        },
        // Stained-glass transmittance and sunbeam illumination strength.
        Parameter {
            name: "glow",
            kind: Kind::Number {
                least: 0.0,
                most: 0.45,
            },
            reshapes: false,
        },
        // Pace of shifting cathedral sunbeams and prismatic glints; still at 0.
        Parameter {
            name: "speed",
            kind: Kind::Number {
                least: 0.0,
                most: 2.0,
            },
            reshapes: false,
        },
    ],
    template: include_str!("vitrail.glsl"),
    draw: |point, values| {
        vitrail(
            point,
            colour_at(values, 0),
            colour_at(values, 3),
            colour_at(values, 6),
            values[9],
            values[10],
        )
    },
    moves: |values, _| values[10] > 0.0,
    pace_millis: 100,
};

/// The software renderer and the appearance checker share this drawing so
/// GLSL ES 1.00, WGSL and CPU evaluation stay in lockstep.
#[must_use]
pub fn vitrail(
    point: Point,
    sapphire: [f32; 3],
    ruby: [f32; 3],
    emerald: [f32; 3],
    glow: f32,
    speed: f32,
) -> [f32; 3] {
    let [u, v] = point.uv;
    let [width, height] = point.size;
    let px = [u * width, v * height];
    let t = point.time * speed;
    let aspect = width / height;
    let pixel = 1.0
        / if point.specks {
            height
        } else {
            CHECKED_SIZE[1]
        };
    let base = point.base;
    let amethyst = mix3(sapphire, ruby, 0.52);
    let amber = [
        (ruby[0] * 1.05 + emerald[0] * 0.45).clamp(0.0, 1.0),
        (ruby[1] * 0.72 + emerald[1] * 0.55).clamp(0.0, 1.0),
        (ruby[2] * 0.22 + emerald[2] * 0.08).clamp(0.0, 1.0),
    ];

    let dx = (u - 0.58) * aspect;
    let dy = v - 0.48;
    let r = (dx * dx + dy * dy).sqrt();
    let rose_r = 0.43 * aspect.min(1.0);
    let inv_rose = 1.0 / rose_r.max(0.001);
    let rn = r * inv_rose;
    let theta = if r > 0.0001 { dy.atan2(dx) } else { 0.0 };
    let ang01 = fract((theta + std::f32::consts::PI) / std::f32::consts::TAU + 1.0);

    let gp = [dx * inv_rose + 20.0, dy * inv_rose + 20.0];
    let ripple =
        0.55 * noise([gp[0] * 6.5, gp[1] * 6.5]) + 0.45 * noise([gp[0] * 14.0, gp[1] * 14.0]);

    let lead_w = 0.0115_f32.max(pixel * inv_rose * 1.45);
    let mut came_d;
    let colour_idx;
    let rose_boost;
    let pane_shade;

    if rn < 1.035 {
        rose_boost = 1.0_f32;
        if rn < 0.165 {
            let s6 = ang01 * 6.0;
            let sec6 = s6.floor();
            let f6 = s6 - sec6;
            let d_rad6 = f6.min(1.0 - f6) * std::f32::consts::FRAC_PI_3 * rn;
            came_d = (rn - 0.165).abs().min((rn - 0.058).abs());
            if rn >= 0.058 {
                came_d = came_d.min(d_rad6);
                colour_idx = sec6 * 2.0 + 3.0;
                pane_shade = 0.96;
            } else {
                colour_idx = 4.0;
                pane_shade = 1.08;
            }
        } else if rn < 0.45 {
            let s12 = ang01 * 12.0;
            let sec12 = s12.floor();
            let f12 = s12 - sec12;
            let tip = (f12 - 0.5).abs() * 2.0;
            let arch1 = 0.445 - 0.062 * tip * tip;
            let d_rad12 = f12.min(1.0 - f12) * std::f32::consts::FRAC_PI_6 * rn;
            came_d = (rn - 0.165)
                .abs()
                .min((rn - 0.45).abs())
                .min(d_rad12)
                .min((rn - arch1).abs());
            if rn < arch1 {
                colour_idx = sec12;
                pane_shade = 0.95;
            } else {
                colour_idx = sec12 + 4.0;
                pane_shade = 0.84;
            }
        } else if rn < 0.78 {
            let s24_raw = ang01 * 24.0 + 0.5;
            let sec24_unwrapped = s24_raw.floor();
            let f24 = s24_raw - sec24_unwrapped;
            let sec24 = exact_mod(sec24_unwrapped, 24.0);
            let tip = (f24 - 0.5).abs() * 2.0;
            let arch2 = 0.775 - 0.068 * tip * tip;
            let mid2 = 0.61 + 0.022 * (f24 * std::f32::consts::TAU).cos();
            let d_rad24 = f24.min(1.0 - f24) * 0.261_799_4 * rn;
            came_d = (rn - 0.45)
                .abs()
                .min((rn - 0.78).abs())
                .min(d_rad24)
                .min((rn - arch2).abs())
                .min((rn - mid2).abs());
            if rn < mid2 {
                colour_idx = sec24 + 1.0;
                pane_shade = 0.92;
            } else if rn < arch2 {
                colour_idx = sec24 * 2.0;
                pane_shade = 0.98;
            } else {
                colour_idx = sec24 + 2.0;
                pane_shade = 0.80;
            }
        } else if rn < 0.992 {
            let s24 = ang01 * 24.0;
            let sec24 = s24.floor();
            let f24 = s24 - sec24;
            let oc_dr = rn - 0.886;
            let oc_da = (f24 - 0.5) * 0.261_799_4 * 0.886;
            let oc_d = (oc_dr * oc_dr + oc_da * oc_da).sqrt();
            let d_rad24 = f24.min(1.0 - f24) * 0.261_799_4 * rn;
            came_d = (rn - 0.78)
                .abs()
                .min((rn - 0.992).abs())
                .min((oc_d - 0.072).abs());
            if oc_d < 0.072 {
                colour_idx = sec24 + 3.0;
                pane_shade = 1.02;
            } else {
                came_d = came_d.min(d_rad24);
                colour_idx = 0.0;
                pane_shade = 0.62;
            }
        } else {
            came_d = 0.0;
            colour_idx = 0.0;
            pane_shade = 0.25;
        }
    } else {
        let qscale = 4.2_f32;
        let q = [
            (dx + dy) * inv_rose * qscale + 32.0,
            (dx - dy) * inv_rose * qscale + 32.0,
        ];
        let qcell = [q[0].floor(), q[1].floor()];
        let qf = [q[0] - qcell[0], q[1] - qcell[1]];
        let qedge = qf[0].min(1.0 - qf[0]).min(qf[1].min(1.0 - qf[1])) / qscale;
        let mullion1 = (dx.abs() * inv_rose - 1.18).abs();
        let mullion2 = (dx.abs() * inv_rose - 1.72).abs();
        came_d = (rn - 1.035).abs().min(qedge).min(mullion1).min(mullion2);
        let qh = hash([qcell[0] + 7.0, qcell[1] + 19.0]);
        colour_idx = (qh * 5.0).floor();
        let dist_fade = 0.36 + 0.44 * (-(rn - 1.035) * 1.15).exp();
        let left_calm = crate::appearance::effect::mix(0.68, 1.0, smoothstep(0.05, 0.34, u));
        pane_shade =
            dist_fade * left_calm * (0.78 + 0.30 * hash([qcell[0] + 29.0, qcell[1] + 11.0]));
        rose_boost = 0.38 + 0.32 * (-(rn - 1.035) * 1.3).exp();
    }

    let bucket = exact_mod(colour_idx, 5.0);
    let jewel = if bucket < 0.5 {
        sapphire
    } else if bucket < 1.5 {
        amethyst
    } else if bucket < 2.5 {
        emerald
    } else if bucket < 3.5 {
        ruby
    } else {
        amber
    };

    let sun_angle = 0.52 + (point.day - 0.5) * 0.95;
    let beam_axis = dx * sun_angle.cos() + dy * sun_angle.sin();
    let s1 = 0.5 + 0.5 * (beam_axis * 7.2 - t * 0.16 + ripple * 1.35).sin();
    let s2 = 0.5 + 0.5 * (beam_axis * 13.5 + t * 0.09 - dy * 2.1).sin();
    let shaft = s1 * s1 * s1 * (0.65 + 0.35 * s2) * (1.0 - 0.42 * point.rain);

    let gr1 = 0.5 + 0.5 * (theta * 12.0 - t * 0.11 + sun_angle * 1.8).sin();
    let gr2 = 0.5 + 0.5 * (theta * 6.0 + t * 0.07 - sun_angle * 1.1).sin();
    let god_rays = gr1
        * gr1
        * (0.55 + 0.45 * gr2)
        * smoothstep(0.06, 0.30, rn)
        * (-rn * 0.55).exp()
        * (1.0 - 0.55 * point.rain);
    let combined_shaft = (shaft + god_rays * 0.52).clamp(0.0, 1.0);

    let day_arc = (((point.day - 0.18) / 0.64).clamp(0.0, 1.0) * std::f32::consts::PI).sin();
    let beam_tint = mix3(
        mix3(sapphire, amethyst, 0.42),
        mix3(amber, [0.95, 0.96, 1.0], 0.45),
        day_arc,
    );

    let pane_bevel = smoothstep(lead_w * 0.85, lead_w * 3.4, came_d);
    let rim_catch = (-(came_d - lead_w * 1.55).abs() / (lead_w * 0.95).max(0.004)).exp();

    let glass_amount = glow
        * pane_shade
        * (0.56 + 0.44 * combined_shaft)
        * (0.76 + 0.24 * ripple)
        * (0.62 + 0.38 * pane_bevel);
    let mut c = mix3(base, jewel, glass_amount.clamp(0.0, 0.72));

    let caustic_lift = glow
        * (0.24 * shaft * rose_boost + 0.22 * god_rays)
        * (0.55 * pane_bevel + 0.45 * rim_catch);
    c = mix3(c, beam_tint, caustic_lift.clamp(0.0, 0.19));

    let came = 1.0 - smoothstep(lead_w * 0.52, lead_w * 1.18, came_d);
    let ridge = 1.0 - smoothstep(0.0, lead_w * 0.40, came_d);
    let lead_col = [
        base[0] * 0.24 + 0.045 * ridge,
        base[1] * 0.24 + 0.055 * ridge,
        base[2] * 0.24 + 0.085 * ridge,
    ];
    c = mix3(c, lead_col, came * 0.92);

    if !point.specks {
        return c;
    }

    let gcell = 38.0_f32;
    let gpos = [px[0] / gcell, px[1] / gcell];
    let ghome = [gpos[0].floor(), gpos[1].floor()];
    if hash([ghome[0] + 37.0, ghome[1] + 13.0]) < 0.34 {
        let gat = [
            0.22 + 0.56 * hash([ghome[0] + 11.0, ghome[1] + 5.0]),
            0.22 + 0.56 * hash([ghome[0] + 7.0, ghome[1] + 23.0]),
        ];
        let grad = 1.0 + 1.3 * hash([ghome[0] + 29.0, ghome[1] + 17.0]);
        let gdx = (gpos[0] - ghome[0] - gat[0]) * gcell;
        let gdy = (gpos[1] - ghome[1] - gat[1]) * gcell;
        let gd = (gdx * gdx + gdy * gdy).sqrt();
        let gglow = 1.0 - smoothstep(0.0, grad, gd);
        let gphase = std::f32::consts::TAU * hash([ghome[0] + 3.0, ghome[1] + 41.0]);
        let gpace = 0.4 + 0.8 * hash([ghome[0] + 53.0, ghome[1] + 11.0]);
        let gshine = 0.25 + 0.75 * (0.5 + 0.5 * (t * gpace + gphase).sin());
        let glint_col = mix3(jewel, [0.95, 0.97, 1.0], 0.65);
        c = mix3(
            c,
            glint_col,
            gglow * gshine * (0.20 + 0.80 * rim_catch) * rose_boost * 0.65,
        );
    }

    if point.rain > 0.5 {
        let col_i = (px[0] / 9.0).floor();
        let lane = hash([col_i, (col_i / 64.0).floor() + 11.0]);
        if lane < 0.36 {
            let s = fract(v * 1.4 - t * (0.10 + 0.14 * lane) + lane * 7.0);
            let drop = smoothstep(0.0, 0.025, s) * (1.0 - smoothstep(0.025, 0.22, s));
            c = mix3(c, [0.75, 0.86, 1.0], drop * 0.14 * (1.0 - came));
        }
    }

    c
}
