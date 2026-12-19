//! Kintsugi black lacquerware (`kintsugi.glsl`): deep Urushi obsidian crossed
//! by organic Voronoi seams of hammered molten gold, subtle ceramic shard
//! depth, hairline fractures and twinkling maki-e gold dust near the veins.

use super::{colour_at, hash, mix3, noise, Definition, Point};
use crate::appearance::effect::{smoothstep, Kind, Parameter};

pub(super) const BACKGROUND: Definition = Definition {
    name: "kintsugi",
    about: "Obsidian lacquerware crossed by organic hammered-gold veins and twinkling maki-e dust.",
    parameters: &[
        Parameter {
            name: "gold",
            kind: Kind::Colour,
            reshapes: false,
        },
        // Warm antique bronze-amber for the glaze sheen and seam collars.
        Parameter {
            name: "amber",
            kind: Kind::Colour,
            reshapes: false,
        },
        // Ceramic shard scale across the display's height.
        Parameter {
            name: "scale",
            kind: Kind::Number {
                least: 1.5,
                most: 8.0,
            },
            reshapes: false,
        },
        // Half-width of the inlaid gold seams in shard coordinates.
        Parameter {
            name: "vein",
            kind: Kind::Number {
                least: 0.005,
                most: 0.06,
            },
            reshapes: false,
        },
        Parameter {
            name: "sheen",
            kind: Kind::Number {
                least: 0.0,
                most: 0.35,
            },
            reshapes: false,
        },
        // Share of dust cells carrying a maki-e gold speck near the seams.
        Parameter {
            name: "dust",
            kind: Kind::Number {
                least: 0.0,
                most: 0.6,
            },
            reshapes: false,
        },
        // Pace of the drifting candlelight glint and gold-dust twinkle; still at 0.
        Parameter {
            name: "speed",
            kind: Kind::Number {
                least: 0.0,
                most: 3.0,
            },
            reshapes: false,
        },
    ],
    template: include_str!("kintsugi.glsl"),
    draw,
    moves: |values, _| values[10] > 0.0,
    pace_millis: 100,
};

fn draw(point: Point, values: &[f32]) -> [f32; 3] {
    let (gold, amber) = (colour_at(values, 0), colour_at(values, 3));
    let (scale, vein, sheen, dust, speed) =
        (values[6], values[7], values[8], values[9], values[10]);
    let (uv, size) = (point.uv, point.size);
    let px = [uv[0] * size[0], uv[1] * size[1]];
    let t = point.time * speed;
    let aspect = size[0] / size[1];
    let p = [uv[0] * aspect * scale, uv[1] * scale];
    let mut c = point.base;

    let glaze = 0.6 * noise([p[0] * 0.85 + 4.0, p[1] * 0.85 + 9.0])
        + 0.4 * noise([p[0] * 1.9 + 17.0, p[1] * 1.9 + 5.0]);
    let rake = 0.5 + 0.5 * ((uv[0] * 1.6 + uv[1] * 1.1) * std::f32::consts::PI - t * 0.06).sin();
    let sheen_lift = sheen * (0.45 * glaze + 0.55 * rake * rake);
    c = mix3(c, amber, sheen_lift * 0.32);

    if !point.specks {
        return c;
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
            let fx = f32::from(ox) - 1.0;
            let cell = [cell_base[0] + fx, cell_base[1] + fy];
            let feat = [
                0.18 + 0.64 * hash([cell[0] + 11.0, cell[1] + 3.0]),
                0.18 + 0.64 * hash([cell[0] + 5.0, cell[1] + 17.0]),
            ];
            let r = [fx + feat[0] - frac_q[0], fy + feat[1] - frac_q[1]];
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
            let fx = f32::from(ox) - 1.0;
            let cell = [cell_base[0] + fx, cell_base[1] + fy];
            let feat = [
                0.18 + 0.64 * hash([cell[0] + 11.0, cell[1] + 3.0]),
                0.18 + 0.64 * hash([cell[0] + 5.0, cell[1] + 17.0]),
            ];
            let r = [fx + feat[0] - frac_q[0], fy + feat[1] - frac_q[1]];
            let diff = [r[0] - mr[0], r[1] - mr[1]];
            let d2 = diff[0] * diff[0] + diff[1] * diff[1];
            if d2 > 0.0001 {
                let len = d2.sqrt();
                let dist =
                    0.5 * (mr[0] + r[0]) * (diff[0] / len) + 0.5 * (mr[1] + r[1]) * (diff[1] / len);
                edge = edge.min(dist);
            }
        }
    }
    edge = edge.max(0.0);

    let w = vein;
    let shard_scale = 1.0 + (shard_id - 0.5) * 0.22 * smoothstep(0.0, w * 2.0, edge);
    c = c.map(|ch| ch * shard_scale);

    let bevel = 1.0 - smoothstep(w * 0.6, w * 3.4, edge);
    c = c.map(|ch| ch * (1.0 - 0.55 * bevel));

    let collar = 1.0 - smoothstep(w * 0.4, w * 1.95, edge);
    let core = 1.0 - smoothstep(0.0, w * 0.92, edge);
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
                let fx = f32::from(ox) - 1.0;
                let cell = [sb[0] + fx, sb[1] + fy];
                let r = [
                    fx + 0.16 + 0.68 * hash([cell[0] + 17.0, cell[1] + 7.0]) - sf[0],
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
        let h_mask = smoothstep(0.56, 0.70, shard_id) * smoothstep(w * 1.1, w * 3.0, edge);
        let hairline =
            (1.0 - smoothstep(0.0, 0.030, fdiff)) * h_mask * (0.42 + 0.58 * (-edge * 2.8).exp());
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
        let dd = ((dp[0] - dhome[0] - dat[0]) * dcell).hypot((dp[1] - dhome[1] - dat[1]) * dcell);
        let dglow = 1.0 - smoothstep(0.0, drad, dd);
        let dphase = std::f32::consts::TAU * hash([dhome[0] + 3.0, dhome[1] + 47.0]);
        let dpace = 0.35 + 0.75 * hash([dhome[0] + 53.0, dhome[1] + 11.0]);
        let dshine = 0.35 + 0.65 * (0.5 + 0.5 * (t * dpace + dphase).sin());
        c = mix3(c, bright_gold, dglow * dshine * (0.35 + 0.65 * near_vein));
    }
    c
}
