//! Bookmatched veneer, a pierced rose and two bridges. Only changed
//! strings are uploaded as they move, one narrow strip per wire.

use super::*;
use std::f32::consts::{PI, TAU};

type Ink = [u8; 4];
type Point2 = [f32; 2];

fn mix(a: Ink, b: Ink, t: f32) -> Ink {
    let mut out = a;
    for i in 0..3 {
        out[i] = (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t.clamp(0., 1.)) as u8;
    }
    out
}

struct Tile {
    rect: SceneRect,
    pixels: Vec<Ink>,
    w: usize,
    h: usize,
    origin: Point2,
    scale: f32,
}

impl Tile {
    fn new(layout: Layout, [x, y, width, height]: [f32; 4]) -> Self {
        let grid = layout.grid;
        let scale = grid.scale() * layout.scale;
        let left = grid.scale() * layout.left;
        let top = grid.scale() * layout.top;
        let l = (left + scale * x).floor();
        let t = (top + scale * y).floor();
        let w = ((left + scale * (x + width)).ceil() - l) as usize;
        let h = ((top + scale * (y + height)).ceil() - t) as usize;
        Self {
            rect: grid.device_rect(l as i32, t as i32, w as i32, h as i32),
            pixels: vec![[0; 4]; w * h],
            w,
            h,
            origin: [l - left, t - top],
            scale,
        }
    }

    fn finish(self) -> RasterSceneElement {
        layer(self.rect, self.w as u32, self.h as u32, self.pixels)
    }

    // Antialias the two ends of a horizontal span in premultiplied RGBA.
    fn span(&mut self, row: usize, left: f32, right: f32, colour: Ink, alpha: f32) {
        let l = left.max(0.);
        let r = right.min(self.w as f32);
        if r <= l {
            return;
        }
        let pixels = &mut self.pixels[row * self.w..][..self.w];
        let first = l as usize;
        let last = r.ceil() as usize - 1;
        let coat = |pixel: &mut Ink, weight: f32| {
            let a = (weight * alpha * 255.).round() as u16;
            for k in 0..4 {
                pixel[k] = ((a * u16::from(colour[k]) + (255 - a) * u16::from(pixel[k]) + 127)
                    / 255) as u8;
            }
        };
        if last == first {
            coat(&mut pixels[first], r - l);
        } else {
            coat(&mut pixels[first], first as f32 + 1. - l);
            coat(&mut pixels[last], r - last as f32);
            if alpha == 1. {
                pixels[first + 1..last].fill(colour);
            } else {
                for pixel in &mut pixels[first + 1..last] {
                    coat(pixel, 1.);
                }
            }
        }
    }

    fn disc(&mut self, x: f32, y: f32, radius: f32, colour: Ink) {
        let cx = self.scale * x - self.origin[0];
        let cy = self.scale * y - self.origin[1];
        let r = self.scale * radius;
        for row in ((cy - r) as usize)..self.h.min((cy + r).ceil() as usize) {
            let dy = row as f32 + 0.5 - cy;
            let d = (r * r - dy * dy).max(0.).sqrt();
            self.span(row, cx - d, cx + d, colour, 1.);
        }
    }

    fn polygon<const N: usize>(&mut self, points: [Point2; N], colour: Ink) {
        let p = points.map(|[x, y]| {
            [
                x * self.scale - self.origin[0],
                y * self.scale - self.origin[1],
            ]
        });
        let first = p.iter().map(|q| q[1]).fold(f32::INFINITY, f32::min) as usize;
        let last = p.iter().map(|q| q[1]).fold(0., f32::max).ceil() as usize;
        for row in first..last.min(self.h) {
            let y = row as f32 + 0.5;
            let mut a = p[N - 1];
            let mut hits = [0.; N];
            let mut n = 0;
            for b in p {
                if (a[1] > y) != (b[1] > y) {
                    hits[n] = a[0] + (b[0] - a[0]) * (y - a[1]) / (b[1] - a[1]);
                    n += 1;
                }
                a = b;
            }
            hits[..n].sort_unstable_by(f32::total_cmp);
            for &[l, r] in hits[..n].as_chunks::<2>().0 {
                self.span(row, l, r, colour, 1.);
            }
        }
    }

    fn bar(&mut self, x: f32, y: f32, w: f32, h: f32, ink: Ink) {
        self.polygon([[x, y], [x + w, y], [x + w, y + h], [x, y + h]], ink);
    }
}

fn layer(rectangle: SceneRect, width: u32, height: u32, pixels: Vec<Ink>) -> RasterSceneElement {
    let pixels = pixels.into_flattened();
    RasterSceneElement {
        rectangle,
        solid_elements_before: 0,
        pointer_opaque: false,
        image: Arc::new(RasterImage {
            id: raster_image_identity(width, height, &pixels),
            width,
            height,
            pixels: pixels.into(),
        }),
    }
}

fn veneer(layout: Layout, colours: [Ink; 8]) -> RasterSceneElement {
    let [ink, walnut, cherry, maple, ..] = colours;
    let mut texture = Vec::with_capacity(256 * 256);
    let o = layout.grid.output;
    for j in 0..256 {
        let y = (j as f32 + 0.5) / 256.;
        let v = (y * o.height as f32 - layout.top) / layout.scale;
        for i in 0..256 {
            let x = (i as f32 + 0.5) / 256.;
            let u = (x * o.width as f32 - layout.left) / layout.scale;
            let seam = (y - 0.5).abs();
            let r = ((u - 275.) / 640.).powi(2) + ((v - 365.) / 480.).powi(2);
            let ripple = (x * 7. + seam * 9.).sin() + 0.35 * (x * 13. - seam * 19.).sin();
            let grain = seam * 335. + ripple * 3. + (r * 6.).sin() * 1.6;
            let noise = ((i * 71 + j * 23 + i * j * 37) % 193) as f32 / 193.;
            let light = 0.64 - (x - 0.52).powi(2) * 1.7 - (y - 0.37).powi(2) * 1.35;
            let figuration = 0.065 * grain.sin() + 0.05 * (grain * 1.84).cos() + 0.065 * noise;
            let base = mix(walnut, cherry, light + figuration);
            let mut wood = mix(base, maple, (0.4 - r) * 0.46);
            let shadow = ((u - 842.) / 425.).abs().powi(8) + ((v - 382.) / 300.).abs().powi(8);
            wood = mix(wood, ink, 0.53 * (1. - shadow).clamp(0., 1.));
            let edge = x.min(1. - x).min(y.min(1. - y));
            texture.push(mix(wood, ink, (0.06 - edge) * 5.));
        }
    }
    layer(SceneRect::from_logical(o), 256, 256, texture)
}

fn rose(layout: Layout, colours: [Ink; 8]) -> RasterSceneElement {
    let [ink, walnut, cherry, maple, brass, ivory, green, pearl] = colours;
    let (x, y) = (270., 363.);
    let mut p = Tile::new(layout, [64., 155., 412., 421.]);
    let polar = |r: f32, a: f32| [x + r * a.cos(), y + r * a.sin()];
    for (r, c) in [
        (197., walnut),
        (195., maple),
        (194., walnut),
        (188., brass),
        (185., ink),
        (180., cherry),
        (176., brass),
        (174., walnut),
        (151., ivory),
        (149., green),
        (144., brass),
        (142., ink),
        (129., walnut),
        (126., maple),
        (124., ink),
    ] {
        p.disc(x, y, r, c);
    }
    for i in 0..60 {
        let angle = TAU * i as f32 / 60.;
        let d = PI / 60.;
        let tip = polar(173., angle);
        let base = polar(152., angle);
        let a = if i % 3 == 0 { pearl } else { maple };
        let b = if i % 3 == 0 { green } else { cherry };
        p.polygon([tip, polar(162., angle - d), base], a);
        p.polygon([tip, polar(162., angle + d), base], b);
        let [cx, cy] = polar(183., angle);
        p.disc(cx, cy, 1.35, ivory);
    }
    for i in 0..12 {
        let angle = TAU * i as f32 / 12.;
        let arc = PI / 12.;
        let [cx, cy] = polar(97., angle);
        p.disc(cx, cy, 23., walnut);
        p.disc(cx, cy, 21., brass);
        p.disc(cx, cy, 18., ink);
        let tip = polar(126., angle + arc);
        let inner = polar(47., angle + arc);
        for side in [-1., 1.] {
            let edge = polar(70., angle + arc + side * arc * 0.68);
            p.polygon([tip, edge, inner], if side < 0. { ivory } else { cherry });
            let edge = polar(70., angle + arc + side * arc * 0.42);
            p.polygon(
                [polar(111., angle + arc), edge, polar(53., angle + arc)],
                if side < 0. { pearl } else { green },
            );
        }
        let a = polar(36., angle + arc);
        let b = polar(36., angle - arc);
        let c = polar(82., angle);
        p.polygon([[x, y], a, c], maple);
        p.polygon([[x, y], b, c], brass);
        p.polygon([polar(34., angle), a, c], cherry);
        let [cx, cy] = polar(137., angle);
        p.disc(cx, cy, 3.6, brass);
        p.disc(cx, cy, 2.1, ivory);
    }
    for (r, c) in [
        (25., ink),
        (22., ivory),
        (20., green),
        (16., ink),
        (8., brass),
        (6., cherry),
    ] {
        p.disc(x, y, r, c);
    }
    p.disc(x - 2., y - 2., 3., ivory);
    p.finish()
}

fn bridge(layout: Layout, spec: &Strings, bottom: bool) -> RasterSceneElement {
    let [ink, walnut, cherry, maple, brass, ivory, green, pearl] =
        spec.colours.map(|c| c.to_rgba());
    let y = if bottom { TOP + LENGTH } else { TOP };
    let side = if bottom { 1. } else { -1. };
    let mut p = Tile::new(
        layout,
        [480., y + if bottom { -12. } else { -76. }, 728., 106.],
    );
    let left = FIRST - 41.;
    let span = LAST - FIRST + 82.;
    for (dy, height, width, c) in [
        (8., 18., 0., walnut),
        (4., 19., 1., ink),
        (1., 17., 2., cherry),
        (-1., 14., 1., maple),
        (-1., 12., 0., walnut),
        (-2., 6., 0., ink),
        (-2., 2., 0., ivory),
        (8., 2., 0., brass),
    ] {
        p.bar(left - width, y + dy, span + 2. * width, height, c);
    }
    let count = spec.tuning.len();
    for i in 0..count {
        let x = resonance::position(count, i);
        let cy = y + side * 51.;
        p.bar(x - 1., y.min(cy), 2., (cy - y).abs(), brass);
        p.bar(x - 0.7, y.min(cy), 0.7, (cy - y).abs(), ivory);
        p.disc(x + 3., cy + 4., 14., walnut);
        for (r, c) in [
            (14., ink),
            (12., maple),
            (11., cherry),
            (9., ink),
            (7., brass),
            (5., ivory),
        ] {
            p.disc(x, cy, r, c);
        }
        p.disc(x + 1., cy + 1., 4.8, brass);
        let a = i as f32 * std::f32::consts::FRAC_PI_2 + side * 0.65;
        let dx = a.sin() * 4.;
        let dy = a.cos() * 4.;
        p.polygon(
            [
                [x - dx - 1., cy - dy],
                [x + dx - 1., cy + dy],
                [x + dx + 1., cy + dy],
                [x - dx + 1., cy - dy],
            ],
            walnut,
        );
        for j in 0..5 {
            p.bar(x - 2., y + side * (23. + j as f32 * 2.), 4., 1.1, ivory);
        }
        if i + 1 < count {
            let m = (x + resonance::position(count, i + 1)) * 0.5;
            p.polygon(
                [[m - 13., cy], [m, cy - 5.], [m + 13., cy], [m, cy + 5.]],
                green,
            );
            p.polygon([[m - 10., cy], [m, cy - 3.], [m + 10., cy]], pearl);
            p.disc(m, cy, 1.7, ivory);
        }
    }
    for x in [left, left + span] {
        p.disc(x, y + 7., 13., ink);
        p.disc(x, y + 7., 10., brass);
        p.disc(x, y + 7., 8., green);
        p.disc(x, y + 7., 4., pearl);
    }
    p.finish()
}

pub(super) fn case(layout: Layout, spec: &Strings) -> Vec<RasterSceneElement> {
    let colours = spec.colours.map(|c| c.to_rgba());
    vec![
        bridge(layout, spec, false),
        bridge(layout, spec, true),
        rose(layout, colours),
        veneer(layout, colours),
    ]
}

pub(super) fn wire(
    layout: Layout,
    spec: &Strings,
    x: f32,
    shape: Shape,
    index: usize,
) -> RasterSceneElement {
    let [ink, _, _, maple, brass, ivory, _, pearl] = spec.colours.map(|c| c.to_rgba());
    let metal = if spec.material == Material::Bronze {
        brass
    } else {
        maple
    };
    // Bound the displacement by the sum of modal amplitudes. The
    // envelope halo also needs space, even when the wire crosses zero.
    let (left, right) = match shape {
        Shape::Still => (4., 5.),
        Shape::Caught { pull, .. } => (9. - pull.min(0.), 9. + pull.max(0.)),
        Shape::Ring { weights, energy } => {
            let travel = weights.into_iter().map(f32::abs).sum::<f32>();
            let radius = (travel + 5.).max(energy * BEND);
            (radius, radius)
        }
    };
    let mut p = Tile::new(layout, [x - left, TOP, left + right, LENGTH]);
    let scale = p.scale;
    let axis = x * scale - p.origin[0];
    let start = TOP * scale - p.origin[1];
    let gauge = 1.17 - index as f32 * 0.068;
    for row in 0..p.h {
        let t = ((row as f32 + 0.5 - start) / (LENGTH * scale)).clamp(0., 1.);
        let centre = axis + shape.offset(t) * scale;
        let profile = 4. * t * (1. - t);
        let w = (scale * (gauge + 0.25 * profile)).max(0.88);
        p.span(row, centre + 2. * scale, centre + 4. * scale, ink, 0.63);
        let energy = match shape {
            Shape::Ring { energy, .. } => {
                let width = BEND * scale * energy * profile;
                p.span(row, axis - width, axis + width, pearl, energy * 0.16);
                energy
            }
            Shape::Caught { fraction, pull } => {
                let halo = (1. - (fraction - t).abs() * 12.).max(0.);
                let width = (2. + halo * 6.) * scale;
                p.span(
                    row,
                    centre - width,
                    centre + width,
                    ivory,
                    halo * halo * 0.5,
                );
                pull.abs() / BEND
            }
            Shape::Still => 0.,
        };
        let glint = (1. - (t - 0.63).abs() * 3.).max(0.);
        p.span(row, centre - w, centre + w, metal, 1.);
        p.span(
            row,
            centre - w * 0.82,
            centre + w * 0.32,
            mix(ivory, pearl, energy * 0.8),
            0.65 + glint * 0.35,
        );
    }
    p.finish()
}
