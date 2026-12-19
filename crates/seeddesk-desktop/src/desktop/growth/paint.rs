//! A wash behind native botanical plates. Joints overlap by their ink
//! outlines. Finished joints never need repainting as their children grow.

use super::*;
use model::{period, Node, RIPEN};
use std::f32::consts::TAU;

type Ink = [u8; 4];

fn mix(a: Ink, b: Ink, t: f32) -> Ink {
    let t = t.clamp(0., 1.);
    let mut result = [255; 4];
    for i in 0..3 {
        result[i] = (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t) as u8;
    }
    result
}

fn raster(rectangle: SceneRect, w: usize, h: usize, pixels: Vec<Ink>) -> RasterSceneElement {
    let pixels = pixels.into_flattened();
    let (width, height) = (w as u32, h as u32);
    RasterSceneElement {
        solid_elements_before: 0,
        rectangle,
        pointer_opaque: false,
        image: Arc::new(RasterImage {
            id: raster_image_identity(width, height, &pixels),
            width,
            height,
            pixels: pixels.into(),
        }),
    }
}

const WASH: (usize, usize) = (256, 180);

/// Build the vault and bottle glass once. The fourth channel stores
/// the transmittance of the glazing, independent of window positions.
pub(super) fn panes(layout: Layout, spec: &Growth) -> Vec<Ink> {
    let [bark, _, leaf, _, ivory, _, glass, sun] = spec.colours.map(|c| c.premultiplied());
    let dark = mix(bark, leaf, 0.64);
    let o = layout.grid.output;
    let (w, h) = WASH;
    let mut pixels = Vec::with_capacity(w * h);
    let columns: Vec<_> = (0..w)
        .map(|i| {
            let u = (i as f32 + 0.5) / w as f32;
            let x = layout.local(u * o.width as f32, 0.).0;
            let dx = (x - 640.) / 640.;
            let pane = ((x + 60.) / 140.).rem_euclid(1.);
            let hill = (x * 0.015).sin() * 35. + (x * 0.066).cos() * 12.;
            (x, dx, pane, hill)
        })
        .collect();
    for j in 0..h {
        let v = (j as f32 + 0.5) / h as f32;
        let y = layout.local(0., v * o.height as f32).1;
        let line = (y - 628.) / 92.;
        let wall = mix(glass, ivory, 0.13 + 0.58 * v);
        for (i, &(x, dx, pane, hill)) in columns.iter().enumerate() {
            let radial = (dx * dx + (v - 0.46).powi(2) * 2.).min(1.);
            let noise = ((i * 73 + j * 19 + i * j * 11) % 251) as f32 / 251.;
            let ridge = (y - dx * dx * 240.).rem_euclid(120.) - 60.;
            let mut c = mix(
                wall,
                sun,
                0.45 - radial * 0.45 + 0.08 * pane + 0.035 * noise,
            );
            // Successive layers of foliage behind the frosted panes.
            let distance = y - 480. + dx.abs() * 145. + hill + noise * 11.;
            c = mix(c, glass, (distance + 95.) / 410.);
            c = mix(c, leaf, ((distance - 30.) / 320.).clamp(0., 0.72));
            // Oblique glints in the glazing. Soften the ironwork by
            // distance to the centre of each rib at this wash's scale.
            let glint = (x * 0.65 + y).rem_euclid(190.);
            let glint = (1. - (glint - 70.).abs() / 45.).max(0.);
            c = mix(c, ivory, glint * glint * (1. - v) * 0.32);
            let mullion = pane * 140. - 5.;
            let light = (ridge - 5.).abs().min((mullion - 5.).abs());
            c = mix(c, ivory, 0.44 - light * 0.052);
            c = mix(c, dark, 0.5 - ridge.abs().min(mullion.abs()) * 0.064);
            let arch = (y - 60. - 240. * dx * dx).abs();
            let jamb = (dx.abs() - 0.73).abs() * 580.;
            let rail = (y - 563.).abs() + 3.;
            let edge = arch.min(jamb).min(rail);
            c = mix(c, sun, 1.55 - edge * 0.075);
            c = mix(c, dark, 1.6 - edge * 0.12);
            c = mix(c, glass, 0.42 - edge * 0.048);
            if line > 0. {
                let tile = ((x - 640.) / (100. + line * 80.)).floor();
                c = mix(
                    dark,
                    glass,
                    0.4 + 0.25 * (tile + line.floor()).rem_euclid(2.),
                );
                if line < 0.09 {
                    c = mix(sun, ivory, 0.4);
                }
            }
            c = mix(c, dark, (radial - 0.55) * 0.65);
            let iron = (edge - 7.).clamp(0., 9.) / 9.;
            let frame = (ridge.abs().min(mullion.abs()) * 0.07 + 0.55).min(1.);
            c[3] = if line > 0. {
                0
            } else {
                (255. * (0.72 - 0.36 * v) * iron * frame) as u8
            };
            pixels.push(c);
        }
    }
    pixels
}

/// The same strips of open sky illuminate both the buds and this wash.
/// Only the wash is scaled to the whole output.
pub(super) fn glass(layout: Layout, spec: &Growth, panes: &[Ink], sky: &Sky) -> RasterSceneElement {
    let (w, h) = WASH;
    let sun = spec.colours[7].premultiplied();
    let o = layout.grid.output;
    let mut pixels = Vec::with_capacity(w * h);
    // Resolve the five skylight strips once per column. Their heights
    // belong to this composition only.
    let heights: [[f32; 5]; WASH.0] = std::array::from_fn(|i| {
        let x = layout
            .local((i as f32 + 0.5) * o.width as f32 / w as f32, 0.)
            .0;
        std::array::from_fn(|k| sky.ceiling(x + 10. * (k as f32 - 2.)))
    });
    for (j, row) in panes.chunks_exact(w).enumerate() {
        let y = layout
            .local(0., (j as f32 + 0.5) * o.height as f32 / h as f32)
            .1;
        for (&c, strip) in row.iter().zip(&heights) {
            let light: u8 = strip.iter().map(|&height| u8::from(y < height)).sum();
            pixels.push(mix(c, sun, f32::from(c[3]) * f32::from(light) / 1275.));
        }
    }
    raster(SceneRect::from_logical(o), w, h, pixels)
}

struct Plate {
    w: usize,
    h: usize,
    pixels: Vec<Ink>,
    grid: OutputGrid,
    position: (i32, i32),
    bounds: [usize; 4],
    scale: f32,
    origin: V,
    inks: [Ink; 8],
}

impl Plate {
    fn new(layout: Layout, spec: &Growth, lo: V, hi: V) -> Self {
        let grid = layout.grid;
        let s = grid.scale() * layout.scale;
        let ox = grid.scale() * layout.origin.0;
        let oy = grid.scale() * layout.origin.1;
        let x = (ox + lo.0 * s).floor();
        let y = (oy + lo.1 * s).floor();
        let w = ((ox + hi.0 * s).ceil() - x) as usize;
        let h = ((oy + hi.1 * s).ceil() - y) as usize;
        Self {
            w,
            h,
            pixels: vec![[0; 4]; w * h],
            grid,
            position: (x as i32, y as i32),
            bounds: [w, h, 0, 0],
            scale: s,
            origin: V(x - ox, y - oy),
            inks: spec.colours.map(|c| c.premultiplied()),
        }
    }

    // Pack only the inked area for hashing, cache and transport.
    fn finish(mut self) -> RasterSceneElement {
        let [x, y, right, bottom] = self.bounds;
        let (width, height) = (right - x, bottom - y);
        for i in 0..height {
            let start = (i + y) * self.w + x;
            self.pixels.copy_within(start..start + width, i * width);
        }
        self.pixels.truncate(width * height);
        let rect = self.grid.device_rect(
            self.position.0 + x as i32,
            self.position.1 + y as i32,
            width as i32,
            height as i32,
        );
        raster(rect, width, height, self.pixels)
    }

    fn pixel(&self, p: V) -> V {
        V(
            p.0 * self.scale - self.origin.0,
            p.1 * self.scale - self.origin.1,
        )
    }

    fn span(&mut self, y: usize, l: f32, r: f32, ink: Ink) {
        let (l, r) = (l.max(0.), r.min(self.w as f32));
        if r <= l {
            return;
        }
        let row = &mut self.pixels[y * self.w..][..self.w];
        let (a, b) = (l as usize, r.ceil() as usize - 1);
        let [left, top, right, bottom] = &mut self.bounds;
        *left = (*left).min(a);
        *top = (*top).min(y);
        *right = (*right).max(b + 1);
        *bottom = (*bottom).max(y + 1);
        let cover = |old: &mut Ink, weight: f32| {
            let t = (255. * weight.clamp(0., 1.)) as u16;
            for i in 0..4 {
                old[i] =
                    ((t * u16::from(ink[i]) + (255 - t) * u16::from(old[i]) + 127) / 255) as u8;
            }
        };
        if a == b {
            cover(&mut row[a], r - l);
        } else {
            cover(&mut row[a], a as f32 + 1. - l);
            row[a + 1..b].fill(ink);
            cover(&mut row[b], r - b as f32);
        }
    }

    fn oval(&mut self, p: V, rx: f32, ry: f32, ink: Ink) {
        let p = self.pixel(p);
        let (rx, ry) = (rx * self.scale, ry * self.scale);
        if ry <= 0. {
            return;
        }
        for y in (p.1 - ry) as usize..self.h.min((p.1 + ry).ceil() as usize) {
            let half = rx * (1. - ((y as f32 + 0.5 - p.1) / ry).powi(2)).max(0.).sqrt();
            self.span(y, p.0 - half, p.0 + half, ink);
        }
    }

    fn dot(&mut self, p: V, r: f32, ink: Ink) {
        self.oval(p, r, r, ink);
    }

    fn quad(&mut self, corners: [V; 4], ink: Ink) {
        let points = corners.map(|p| self.pixel(p));
        let lo = points.iter().map(|p| p.1).fold(f32::INFINITY, f32::min) as usize;
        let hi = points.iter().map(|p| p.1).fold(0., f32::max).ceil() as usize;
        for row in lo..hi.min(self.h) {
            let y = row as f32 + 0.5;
            let (mut left, mut right) = (f32::INFINITY, f32::NEG_INFINITY);
            let mut a = points[3];
            for b in points {
                if (a.1 > y) != (b.1 > y) {
                    let x = a.0 + (b.0 - a.0) * (y - a.1) / (b.1 - a.1);
                    left = left.min(x);
                    right = right.max(x);
                }
                a = b;
            }
            self.span(row, left, right, ink);
        }
    }

    fn stroke(&mut self, a: V, b: V, r: f32, s: f32, ink: Ink) {
        let len = a.distance2(b).sqrt().max(0.01);
        let normal = V((a.1 - b.1) / len, (b.0 - a.0) / len);
        self.quad(
            [
                a.offset(normal, -r),
                a.offset(normal, r),
                b.offset(normal, s),
                b.offset(normal, -s),
            ],
            ink,
        );
    }

    fn leaf(&mut self, p: V, angle: f32, length: f32, width: f32, young: f32) {
        if length < 1. {
            return;
        }
        let [bark, _, green, lime, ivory, _, glass, _] = self.inks;
        let axis = V::heading(angle);
        let across = axis.normal();
        let edge = mix(bark, green, 0.8);
        let face = mix(green, lime, 0.15 + young * 0.53);
        let glow = mix(lime, ivory, 0.24);
        let centre = |t: f32| {
            p.offset(axis, length * t)
                .offset(across, 0.3 * width * t * (1. - t))
        };
        let tip = centre(1.);
        for side in [-1., 1.] {
            let lit = (side * axis.0) < 0.;
            let base = if lit { face } else { mix(green, glass, 0.2) };
            let mut prev = p;
            for (i, w) in [0.57, 0.89, 1., 0.91, 0.72, 0.46, 0.21, 0.]
                .iter()
                .enumerate()
            {
                let t = (i + 1) as f32 / 8.;
                let mid = centre(t);
                let outer = mid.offset(across, w * width * side);
                let light = if lit { 0.26 } else { 0.12 };
                self.quad(
                    [centre(t - 0.125), prev, outer, mid],
                    mix(base, lime, light * t),
                );
                self.stroke(prev, outer, 0.64, 0.64, edge);
                prev = outer;
            }
            for i in 1..=4 {
                let t = i as f32 * 0.15;
                self.stroke(
                    centre(t),
                    centre(t + 0.17).offset(across, side * width * (0.9 - t * 0.7)),
                    0.55,
                    0.12,
                    mix(base, glow, 0.54),
                );
            }
        }
        self.stroke(p, tip, 1.05, 0.13, glow);
    }

    fn blossom(&mut self, p: V, r: f32) {
        let [bark, _, green, _, ivory, fruit, _, sun] = self.inks;
        let white = mix([255; 4], ivory, 0.16);
        for i in 0..5 {
            let axis = V::heading(12. + i as f32 * 72.);
            let q = p.offset(axis, r * 0.59);
            self.dot(q, r * 0.47, mix(bark, green, 0.5));
            self.dot(q, r * 0.41, ivory);
            self.dot(q.offset(axis, 0.08 * r), r * 0.31, white);
            self.stroke(p, q, r * 0.12, 0.4, mix(fruit, sun, 0.7));
        }
        self.dot(p, 0.22 * r, fruit);
        for i in 0..7 {
            self.dot(
                p.offset(V::heading(i as f32 * 51.), 0.18 * r),
                0.061 * r,
                sun,
            );
        }
    }

    fn orange(&mut self, p: V, r: f32) {
        let [bark, _, _, _, ivory, fruit, _, sun] = self.inks;
        self.dot(p, r, bark);
        self.dot(p, 0.95 * r, fruit);
        self.dot(p, 0.8 * r, ivory);
        for i in 0..10 {
            let angle = i as f32 * TAU / 10.;
            let radial = |theta: f32, s: f32| p.offset(V(theta.cos(), theta.sin()), s * r);
            let c = mix(fruit, sun, 0.08 + 0.36 * angle.cos().abs());
            for j in 0..4 {
                let a = angle + 0.043 + 0.135 * j as f32;
                self.quad(
                    [
                        radial(a, 0.14),
                        radial(a, 0.735),
                        radial(a + 0.14, 0.735),
                        radial(a + 0.14, 0.14),
                    ],
                    c,
                );
            }
            self.stroke(
                radial(angle + 0.26, 0.38),
                radial(angle + 0.31, 0.64),
                r * 0.05,
                0.2,
                mix(c, ivory, 0.62),
            );
            self.dot(radial(angle, 0.88), 0.03 * r, sun);
        }
    }
}

pub(super) fn planter(layout: Layout, spec: &Growth) -> RasterSceneElement {
    let mut p = Plate::new(layout, spec, V(492., 559.), V(788., 673.));
    let [bark, wood, green, _, ivory, orange, glass, sun] = p.inks;
    let dark = mix(bark, green, 0.6);
    p.oval(V(640., 659.), 137., 11., dark);
    p.quad(
        [V(548., 587.), V(732., 587.), V(709., 660.), V(571., 660.)],
        dark,
    );
    for (x, c) in [
        (88., glass),
        (78., mix(green, glass, 0.3)),
        (68., mix(glass, ivory, 0.25)),
        (55., glass),
    ] {
        p.quad(
            [
                V(640. - x, 590.),
                V(640. + x, 590.),
                V(640. + x - 20., 656.),
                V(640. - x + 20., 656.),
            ],
            c,
        );
    }
    for (y, w, r, ink) in [
        (651., 71., 2., sun),
        (644., 71., 1., sun),
        (608., 84., 1., ivory),
        (592., 96., 10., bark),
        (591., 94., 7., wood),
        (587., 94., 3., sun),
    ] {
        p.stroke(V(640. - w, y), V(640. + w, y), r, r, ink);
    }
    p.oval(V(640., 584.), 96., 10., orange);
    p.oval(V(640., 582.), 91., 8., bark);
    for i in -2..=2 {
        let x = 640. + i as f32 * 29.;
        let q = V(x, 626.);
        p.quad(
            [V(x - 13., 626.), V(x, 611.), V(x + 13., 626.), V(x, 641.)],
            mix(green, bark, 0.35),
        );
        p.blossom(q, 9.);
    }
    p.finish()
}

pub(super) fn shoot(
    layout: Layout,
    spec: &Growth,
    index: usize,
    start: V,
    node: Node,
) -> RasterSceneElement {
    let end = node.end;
    let mut p = Plate::new(
        layout,
        spec,
        V(start.0.min(end.0) - 60., start.1.min(end.1) - 60.),
        V(start.0.max(end.0) + 60., start.1.max(end.1) + 60.),
    );
    let [bark, wood, green, lime, ivory, _, _, sun] = p.inks;
    let step = period(spec) as f32;
    let age = node.age as f32;
    let t = (age / step).min(1.);
    let extension = ((t - 0.15) / 0.85).clamp(0., 1.);
    let ripe = ((age - step) / RIPEN as f32).clamp(0., 1.);
    let sign = if index.is_multiple_of(2) { 1. } else { -1. };
    let trunk = node.parent.is_none();
    let arm = node.depth == 0;
    let length = start.distance2(end).sqrt();
    let axis = V((end.0 - start.0) / length, (end.1 - start.1) / length);
    let n = axis.normal();
    let bend = if trunk {
        9.
    } else if arm {
        3.
    } else {
        3.6 + 1.5 * (index as f32).sin()
    };
    let curve = |u: f32| {
        start
            .towards(end, u)
            .offset(n, sign * bend * (u * TAU).sin())
    };
    let size = if trunk {
        13.
    } else if arm {
        7.5
    } else {
        4.6 - 0.28 * f32::from(node.depth)
    };
    let radius = |u: f32| size * (1. - u * 0.42) * (0.65 + 0.35 * ripe);
    // Finish a band along the whole curve before the next one. This
    // keeps the illuminated grain continuous through the broad elbows.
    let a = curve(extension);
    let sap = mix(lime, wood, ripe);
    for (offset, width, ink) in [
        (0., 1., mix(green, bark, ripe)),
        (-0.15, 0.65, mix(bark, sap, 0.61)),
        (-0.34, 0.39, sap),
        (-0.49, 0.10, mix(sun, wood, 0.34)),
    ] {
        let point = |u| curve(u).offset(n, offset * radius(u));
        let mut last = point(0.);
        let mut r = width * radius(0.);
        for i in 1..=12 {
            let u = extension * i as f32 / 12.;
            let next = point(u);
            let s = width * radius(u);
            if trunk {
                p.oval(last, r, r.min(3.), ink);
            } else {
                p.dot(last, r, ink);
            }
            p.stroke(last, next, r, s, ink);
            last = next;
            r = s;
        }
    }
    if trunk {
        return p.finish();
    }
    let leaf = ((t - 0.62) * 1.35 + ripe * 0.8).clamp(0., 1.);
    let heading = if arm {
        if axis.0 < 0. {
            -65.
        } else {
            65.
        }
    } else {
        axis.0.atan2(-axis.1).to_degrees()
    };
    if leaf > 0. {
        p.leaf(
            curve(0.56),
            heading + sign * (21. + 49. * leaf),
            leaf * (43. + 5. * sign),
            13. * leaf * leaf,
            1. - ripe,
        );
        p.leaf(
            a,
            heading - sign * (19. + 42. * leaf),
            leaf * 49.,
            14. * leaf * leaf,
            1. - ripe,
        );
    }
    let bud = 4. + (1. - extension) * t.min(0.15) * 26.;
    p.dot(a, bud, green);
    p.dot(a, bud * 0.78, lime);
    p.dot(a.offset(V(-1., -1.), 1.), bud * 0.3, ivory);
    if !arm && ripe > 0.15 {
        let growth = (ripe - 0.15) / 0.85;
        let stalk = V(sign * 11., 13.);
        let q = a.offset(stalk, growth);
        p.stroke(a, q, 1.6, 1., green);
        if node.depth.is_multiple_of(3) {
            p.orange(q.offset(V(0., 16.), growth), 23. * growth);
        } else {
            p.blossom(q, 14. * growth);
        }
    }
    p.finish()
}
