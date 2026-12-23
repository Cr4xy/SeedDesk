//! Static optical-bench table, graduated rotary stage, and crown-glass prism.
//!
//! All vector fills are oriented clockwise (`NonZero`), all strokes use
//! `LineJoin::Bevel`, and every ring, tick band, and prism facet/edge is
//! partitioned so its rasterized tile stays strictly `<= 2048` device pixels
//! even at 3x HiDPI on `7680x2160` displays.

use seeddesk_theme_kit::math::{sin_cos, PI, TAU};
use seeddesk_theme_sdk::{
    emit_rect, emit_sdf_box, rgba_u32, DecorationLayer, LineCap, LineJoin, PathStyle, Rect, Stroke,
    VectorPathBuilder,
};

const CENTRE_X: f32 = 0.28;
const CENTRE_Y: f32 = 0.36;
const HEIGHT_FRAC: f32 = 0.32;
const TAN_30: f32 = 0.577_350_27;
/// `4/3 * tan(PI / 12)` cubic Bezier handle constant for a 60-degree circular arc.
const SEXTANT_K: f32 = 0.357_265_55;
/// `4/3 * tan(PI / 8)` cubic Bezier handle constant for a 90-degree circular arc.
const QUADRANT_K: f32 = 0.552_284_75;

// Palette from Spectrum's optical bench (`#040913`, `#142f44`, `#79b0c3`, `#99e5fe`, `#fff0cf`).
const INK: [u8; 3] = [0x04, 0x09, 0x13];
const POOL: [u8; 3] = [0x14, 0x2f, 0x44];
const RULE: [u8; 3] = [0x79, 0xb0, 0xc3];
const GLASS: [u8; 3] = [0x99, 0xe5, 0xfe];
const WARM: [u8; 3] = [0xff, 0xf0, 0xcf];
const WHITE: [u8; 3] = [0xff, 0xff, 0xff];

#[inline]
const fn mix_rgb(a: [u8; 3], b: [u8; 3], num: u16, den: u16) -> [u8; 3] {
    let inv = den - num;
    [
        ((a[0] as u16 * inv + b[0] as u16 * num + den / 2) / den) as u8,
        ((a[1] as u16 * inv + b[1] as u16 * num + den / 2) / den) as u8,
        ((a[2] as u16 * inv + b[2] as u16 * num + den / 2) / den) as u8,
    ]
}

#[inline]
const fn pack_rgb(rgb: [u8; 3], alpha: u8) -> u32 {
    rgba_u32(rgb[0], rgb[1], rgb[2], alpha)
}

#[inline]
fn rgb_f32(rgb: [u8; 3], a: f32) -> [f32; 4] {
    [
        f32::from(rgb[0]) / 255.0,
        f32::from(rgb[1]) / 255.0,
        f32::from(rgb[2]) / 255.0,
        a,
    ]
}

#[inline]
fn bevel_stroke(rgba: u32, width: f32) -> Stroke {
    Stroke {
        rgba,
        width,
        cap: LineCap::Butt,
        join: LineJoin::Bevel,
        miter_limit: 2.0,
    }
}

#[inline]
fn mid(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    [0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1])]
}

#[inline]
fn lerp2(a: [f32; 2], b: [f32; 2], t: f32) -> [f32; 2] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

/// Emits a closed clockwise triangle (`NonZero` fill, plus optional thin bevel
/// seam-seal stroke in the same colour when `seal_width > 0.0`).
fn emit_cw_tri(
    path: &mut VectorPathBuilder<128>,
    p0: [f32; 2],
    mut p1: [f32; 2],
    mut p2: [f32; 2],
    fill_rgba: u32,
    seal_width: f32,
) {
    let cross = (p1[0] - p0[0]) * (p2[1] - p0[1]) - (p1[1] - p0[1]) * (p2[0] - p0[0]);
    if cross < 0.0 {
        let tmp = p1;
        p1 = p2;
        p2 = tmp;
    }
    path.clear();
    path.move_to(p0).line_to(p1).line_to(p2).close();
    let style = PathStyle {
        fill: Some(fill_rgba),
        stroke: if seal_width > 0.0 {
            Some(bevel_stroke(fill_rgba, seal_width))
        } else {
            None
        },
        even_odd: false,
        opacity: 1.0,
    };
    let _ = path.emit(DecorationLayer::Background, &style);
}

/// Emits a closed clockwise quad (`NonZero` fill).
fn emit_cw_quad(
    path: &mut VectorPathBuilder<128>,
    p0: [f32; 2],
    mut p1: [f32; 2],
    p2: [f32; 2],
    mut p3: [f32; 2],
    fill_rgba: u32,
) {
    let cross = (p1[0] - p0[0]) * (p2[1] - p0[1]) - (p1[1] - p0[1]) * (p2[0] - p0[0]);
    if cross < 0.0 {
        let tmp = p1;
        p1 = p3;
        p3 = tmp;
    }
    path.clear();
    path.move_to(p0).line_to(p1).line_to(p2).line_to(p3).close();
    let _ = path.emit(DecorationLayer::Background, &PathStyle::filled(fill_rgba));
}

/// Emits a filled CW disc using 4 quadrant cubic Beziers (`NonZero`).
fn emit_cw_disc(path: &mut VectorPathBuilder<128>, c: [f32; 2], r: f32, fill_rgba: u32) {
    if r <= 0.1 {
        return;
    }
    let k = r * QUADRANT_K;
    path.clear();
    // CW in y-down screen coordinates: right -> bottom -> left -> top -> right.
    path.move_to([c[0] + r, c[1]])
        .cubic_to([c[0] + r, c[1] + k], [c[0] + k, c[1] + r], [c[0], c[1] + r])
        .cubic_to([c[0] - k, c[1] + r], [c[0] - r, c[1] + k], [c[0] - r, c[1]])
        .cubic_to([c[0] - r, c[1] - k], [c[0] - k, c[1] - r], [c[0], c[1] - r])
        .cubic_to([c[0] + k, c[1] - r], [c[0] + r, c[1] - k], [c[0] + r, c[1]])
        .close();
    let _ = path.emit(DecorationLayer::Background, &PathStyle::filled(fill_rgba));
}

/// Emits one stroked line segment with `LineJoin::Bevel`.
fn emit_segment(
    path: &mut VectorPathBuilder<128>,
    a: [f32; 2],
    b: [f32; 2],
    width: f32,
    rgba: u32,
) {
    path.clear();
    path.move_to(a).line_to(b);
    let _ = path.emit(
        DecorationLayer::Background,
        &PathStyle::stroked(bevel_stroke(rgba, width)),
    );
}

/// Emits one 60-degree circular arc (`start_angle .. start_angle + PI/3`)
/// as a single cubic Bezier stroke so even 3x HiDPI on `7680x2160` keeps every
/// ring tile well below `2048` device pixels.
fn emit_ring_sextant(
    path: &mut VectorPathBuilder<128>,
    c: [f32; 2],
    r: f32,
    start_angle: f32,
    width: f32,
    rgba: u32,
) {
    if r <= 1.0 {
        return;
    }
    let end_angle = start_angle + PI / 3.0;
    let (s0, c0) = sin_cos(start_angle);
    let (s1, c1) = sin_cos(end_angle);
    let p0 = [c[0] + c0 * r, c[1] + s0 * r];
    let p3 = [c[0] + c1 * r, c[1] + s1 * r];
    let h = r * SEXTANT_K;
    // Tangent along increasing angle in y-down screen coordinates is `(-sin, cos)`.
    let p1 = [p0[0] - s0 * h, p0[1] + c0 * h];
    let p2 = [p3[0] + s1 * h, p3[1] - c1 * h];
    path.clear();
    path.move_to(p0).cubic_to(p1, p2, p3);
    let _ = path.emit(
        DecorationLayer::Background,
        &PathStyle::stroked(bevel_stroke(rgba, width)),
    );
}

/// Draws the dark optical table, radial pool wash, graduated rotary stage
/// (3 rings, 240 ticks in 6 batched sextants, 3 slotted adjusters), and
/// crown-glass prism onto `DecorationLayer::Background`.
pub fn draw_bench(width: f32, height: f32, path: &mut VectorPathBuilder<128>) {
    let centre = [width * CENTRE_X, height * CENTRE_Y];
    let min_dim = if width < height { width } else { height };
    let h = min_dim * HEIGHT_FRAC;
    let w = h * TAN_30;

    // 1. Dark optical table base + subtle concentric radial pool glow around the prism.
    let _ = emit_rect(
        DecorationLayer::Background,
        Rect::new(0.0, 0.0, width, height),
        rgb_f32(INK, 1.0),
    );
    for (radius_mul, alpha) in [(1.55_f32, 0.24_f32), (1.05, 0.28), (0.65, 0.34)] {
        let rad = h * radius_mul;
        let _ = emit_sdf_box(
            DecorationLayer::Background,
            Rect::new(centre[0] - rad, centre[1] - rad, rad * 2.0, rad * 2.0),
            rad,
            rgb_f32(POOL, alpha),
        );
    }

    // Prism vertices in CW screen order: bottom-left `a`, top apex `b`, bottom-right `c`.
    let a = [centre[0] - w, centre[1] + h * 0.5];
    let b = [centre[0], centre[1] - h * 0.5];
    let c = [centre[0] + w, centre[1] + h * 0.5];
    let centroid = [(a[0] + b[0] + c[0]) / 3.0, (a[1] + b[1] + c[1]) / 3.0];

    // Circumradius of the equilateral 60-degree prism is `(2/3) * h`.
    let r = (2.0 / 3.0 + 0.08) * h;

    // 2. Graduated rotary stage: 3 concentric rings partitioned into 6 sextants each.
    let rings = [
        (r - 4.0, pack_rgb(RULE, 115)),      // 0.45
        (r - 9.0, pack_rgb(RULE, 41)),       // 0.16
        (r + 0.056 * h, pack_rgb(RULE, 61)), // 0.24
    ];
    let mut ring_idx = 0usize;
    while ring_idx < rings.len() {
        let (rad, rgba) = rings[ring_idx];
        let mut sextant = 0usize;
        while sextant < 6 {
            let start = (sextant as f32) * (PI / 3.0);
            emit_ring_sextant(path, centroid, rad, start, 1.0, rgba);
            sextant += 1;
        }
        ring_idx += 1;
    }

    // 3. 240 radial graduation ticks batched into 6 sextants (40 ticks each):
    //    minor + medium ticks (36 ticks = 72 cmds) and major ticks (4 ticks = 8 cmds).
    let rule_minor = pack_rgb(RULE, 87); // 0.34
    let rule_major = pack_rgb(RULE, 173); // 0.68
    let mut sextant = 0usize;
    while sextant < 6 {
        let base = sextant * 40;

        // Minor + medium ticks in this sextant.
        path.clear();
        let mut k = 0usize;
        while k < 40 {
            let tick = base + k;
            if tick % 10 != 0 {
                let angle = (tick as f32) * (TAU / 240.0);
                let (sn, cs) = sin_cos(angle);
                let len = if tick % 5 == 0 { 0.030 * h } else { 0.012 * h };
                let p0 = [centroid[0] + cs * r, centroid[1] + sn * r];
                let p1 = [centroid[0] + cs * (r + len), centroid[1] + sn * (r + len)];
                path.move_to(p0).line_to(p1);
            }
            k += 1;
        }
        let _ = path.emit(
            DecorationLayer::Background,
            &PathStyle::stroked(bevel_stroke(rule_minor, 0.85)),
        );

        // Major ticks (every 10th) in this sextant.
        path.clear();
        k = 0;
        while k < 40 {
            let tick = base + k;
            if tick % 10 == 0 {
                let angle = (tick as f32) * (TAU / 240.0);
                let (sn, cs) = sin_cos(angle);
                let len = 0.045 * h;
                let p0 = [centroid[0] + cs * r, centroid[1] + sn * r];
                let p1 = [centroid[0] + cs * (r + len), centroid[1] + sn * (r + len)];
                path.move_to(p0).line_to(p1);
            }
            k += 1;
        }
        let _ = path.emit(
            DecorationLayer::Background,
            &PathStyle::stroked(bevel_stroke(rule_major, 1.4)),
        );

        sextant += 1;
    }

    // 4. Three slotted adjusters & warm index lines at 30, 150, and 270 degrees.
    let adjuster_angles = [PI / 6.0, 5.0 * PI / 6.0, 1.5 * PI];
    let rule_half = pack_rgb(RULE, 128);
    let ink_solid = pack_rgb(INK, 255);
    let rule_solid = pack_rgb(RULE, 255);
    let warm_solid = pack_rgb(WARM, 255);
    let mut ai = 0usize;
    while ai < 3 {
        let theta = adjuster_angles[ai];
        let (sn, cs) = sin_cos(theta);
        let q = [
            centroid[0] + cs * (r + 0.09 * h),
            centroid[1] + sn * (r + 0.09 * h),
        ];
        let arm = [cs * (0.012 * h), sn * (0.012 * h)];
        emit_cw_disc(path, q, 0.023 * h, rule_half);
        emit_cw_disc(path, q, 0.019 * h, ink_solid);
        emit_segment(
            path,
            [q[0] - arm[0], q[1] - arm[1]],
            [q[0] + arm[0], q[1] + arm[1]],
            1.5,
            rule_solid,
        );
        emit_segment(
            path,
            [
                centroid[0] + cs * (r - 0.095 * h),
                centroid[1] + sn * (r - 0.095 * h),
            ],
            [
                centroid[0] + cs * (r - 0.03 * h),
                centroid[1] + sn * (r - 0.03 * h),
            ],
            1.5,
            warm_solid,
        );
        ai += 1;
    }

    // 5. Dark crown-glass prism: three differently lit facets meeting at an
    //    off-centre ridge, split at edge midpoints so every facet tile stays
    //    strictly <= 2048 device px even at 3x HiDPI on 7680x2160.
    let ridge = [centroid[0] - h * 0.19, centroid[1] + h * 0.17];
    let facet_ab = pack_rgb(mix_rgb(POOL, GLASS, 28, 100), 255);
    let facet_bc = pack_rgb(mix_rgb(INK, POOL, 68, 100), 255);
    let facet_ca = pack_rgb(mix_rgb(POOL, GLASS, 22, 100), 255);

    let m_ab = mid(a, b);
    let m_bc = mid(b, c);
    let m_ca = mid(c, a);
    emit_cw_tri(path, a, m_ab, ridge, facet_ab, 0.75);
    emit_cw_tri(path, m_ab, b, ridge, facet_ab, 0.75);
    emit_cw_tri(path, b, m_bc, ridge, facet_bc, 0.75);
    emit_cw_tri(path, m_bc, c, ridge, facet_bc, 0.75);
    emit_cw_tri(path, c, m_ca, ridge, facet_ca, 0.75);
    emit_cw_tri(path, m_ca, a, ridge, facet_ca, 0.75);

    // 6. Ground bevels, internal ghost triangle, inner bevel rim, outer glass
    //    outline, and corner specular catches (split at edge midpoints).
    let bevel_rgba = pack_rgb(GLASS, 118); // ~0.46 avg across bevel
    let ghost_rgba = pack_rgb(RULE, 77); // 0.30
    let inner_rgba = pack_rgb(GLASS, 217); // 0.85
    let outer_rgba = pack_rgb(GLASS, 255);
    let catch_rgba = pack_rgb(WHITE, 255);
    let glow_rgba = pack_rgb(GLASS, 82);

    let edges = [(a, b, m_ab), (b, c, m_bc), (c, a, m_ca)];
    let mut ei = 0usize;
    while ei < 3 {
        let (p, q, m) = edges[ei];
        let p_bev = lerp2(p, centroid, 0.046);
        let q_bev = lerp2(q, centroid, 0.046);
        let m_bev = lerp2(m, centroid, 0.046);
        emit_cw_quad(path, p, m, m_bev, p_bev, bevel_rgba);
        emit_cw_quad(path, m, q, q_bev, m_bev, bevel_rgba);

        let p_gh = lerp2(p, centroid, 0.11);
        let q_gh = lerp2(q, centroid, 0.11);
        let m_gh = lerp2(m, centroid, 0.11);
        emit_segment(path, p_gh, m_gh, 1.0, ghost_rgba);
        emit_segment(path, m_gh, q_gh, 1.0, ghost_rgba);

        let p_in = lerp2(p, centroid, 0.044);
        let q_in = lerp2(q, centroid, 0.044);
        let m_in = lerp2(m, centroid, 0.044);
        emit_segment(path, p_in, m_in, 1.2, inner_rgba);
        emit_segment(path, m_in, q_in, 1.2, inner_rgba);

        emit_segment(path, p, m, 1.8, outer_rgba);
        emit_segment(path, m, q, 1.8, outer_rgba);

        emit_segment(path, p, lerp2(p, q, 0.19), 2.1, catch_rgba);
        emit_cw_disc(path, p, h * 0.036, glow_rgba);
        ei += 1;
    }
}
