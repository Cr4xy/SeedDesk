//! Hand-cut silhouettes. The backcloth stays in the scene unchanged.
//! Only a tight, transparent rectangle around the performer is repainted.

use super::*;
use std::f32::consts::TAU;

type Ink = [u8; 4];

fn mix(a: Ink, b: Ink, t: f32) -> Ink {
    let mut out = a;
    for i in 0..3 {
        out[i] = (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t.clamp(0., 1.)) as u8;
    }
    out
}

struct Paper {
    width: usize,
    height: usize,
    pixels: Vec<Ink>,
    offset: V,
    scale: V,
}

impl Paper {
    fn new(width: usize, height: usize, offset: V, size: V) -> Self {
        Self {
            width,
            height,
            offset,
            scale: V(width as f32 / size.0, height as f32 / size.1),
            pixels: vec![[0; 4]; width * height],
        }
    }

    fn layer(self, rect: Rect) -> RasterSceneElement {
        let width = self.width as u32;
        let height = self.height as u32;
        let pixels = self.pixels.into_flattened();
        RasterSceneElement {
            solid_elements_before: 0,
            rectangle: SceneRect::from_logical(rect),
            pointer_opaque: false,
            image: Arc::new(RasterImage {
                id: raster_image_identity(width, height, &pixels),
                width,
                height,
                pixels: pixels.into(),
            }),
        }
    }

    // Even-odd fill with partial coverage at the two ends of each span.
    // All paths are small fixed arrays authored here.
    fn cut<const N: usize>(&mut self, points: [V; N], colour: Ink) {
        let p = points.map(|v| {
            V(
                (v.0 - self.offset.0) * self.scale.0,
                (v.1 - self.offset.1) * self.scale.1,
            )
        });
        let top = p.iter().map(|p| p.1).fold(f32::INFINITY, f32::min).floor() as usize;
        let end = p.iter().map(|p| p.1).fold(0., f32::max).ceil() as usize;
        let mut crossings = [0.; N];
        for row in top..end.min(self.height) {
            let y = row as f32 + 0.5;
            let mut n = 0;
            let mut a = p[N - 1];
            for b in p {
                if (a.1 > y) != (b.1 > y) {
                    crossings[n] = a.0 + (b.0 - a.0) * (y - a.1) / (b.1 - a.1);
                    n += 1;
                }
                a = b;
            }
            crossings[..n].sort_unstable_by(f32::total_cmp);
            let scan = &mut self.pixels[row * self.width..(row + 1) * self.width];
            for edge in crossings[..n].as_chunks::<2>().0 {
                let lo = edge[0].max(0.);
                let hi = edge[1].min(self.width as f32);
                if hi <= lo {
                    continue;
                }
                let first = lo as usize;
                let last = hi.ceil() as usize - 1;
                let coat = |pixel: &mut Ink, t: f32| {
                    let coverage = (t * 255.) as u16;
                    for k in 0..4 {
                        pixel[k] = ((coverage * colour[k] as u16
                            + (255 - coverage) * pixel[k] as u16
                            + 127)
                            / 255) as u8;
                    }
                };
                if first == last {
                    coat(&mut scan[first], hi - lo);
                } else {
                    coat(&mut scan[first], first as f32 + 1. - lo);
                    scan[first + 1..last].fill(colour);
                    coat(&mut scan[last], hi - last as f32);
                }
            }
        }
    }

    fn oval(&mut self, p: V, x: f32, y: f32, ink: Ink) {
        self.cut::<28>(
            std::array::from_fn(|i| {
                let (s, c) = (TAU * i as f32 / 28.).sin_cos();
                p + V(x * c, y * s)
            }),
            ink,
        );
    }

    fn strip(&mut self, a: V, b: V, thickness: f32, ink: Ink) {
        let n = (b - a).normal() * (thickness * 0.5 / (b - a).length().max(0.01));
        self.cut([a - n, b - n, b + n, a + n], ink);
    }
}

pub(super) fn landscape(grid: OutputGrid, spec: &Puppet) -> RasterSceneElement {
    let o = grid.output;
    let [ink, dusk, amber, sun, hill, _, _, _] = spec.colours.map(|c| c.to_rgba());
    // Only this final passive sheet may be sampled across the output.
    let (w, h) = (256, 256);
    let mut p = Paper::new(w, h, V(0., 0.), V(1280., 720.));
    let aspect = (o.height as f32 / o.width as f32) * 1280. / 720.;
    let horizon = 382.;
    for (y, row) in p.pixels.chunks_exact_mut(w).enumerate() {
        let y = y as f32 * 720. / h as f32;
        let c = if y < 143. {
            mix(dusk, hill, y / 143.)
        } else if y < horizon {
            mix(hill, amber, (y - 143.) / 185.)
        } else if y < 550. {
            mix(hill, amber, (y - horizon) / 130.)
        } else {
            mix(amber, dusk, (y - 550.) / 149.)
        };
        row.fill(c);
    }
    for (r, amount) in [(151., 0.18), (131., 0.37), (108., 1.)] {
        p.oval(V(904., 277.), r * aspect, r, mix(amber, sun, amount));
    }
    for (x, y, span) in [
        (124., 167., 348.),
        (318., 188., 253.),
        (792., 247., 192.),
        (880., 258., 227.),
        (550., 271., 292.),
        (381., 216., 70.),
    ] {
        p.cut(
            [
                V(x, y),
                V(x + span * 0.64, y - 4.),
                V(x + span, y + 1.),
                V(x + span * 0.42, y + 3.),
            ],
            mix(amber, sun, 0.23),
        );
    }
    for i in 0..3 {
        let coast = mix(amber, hill, 0.34 + 0.28 * i as f32);
        let mut ridge = std::array::from_fn::<_, 43, _>(|j| {
            let x = j as f32 * 32.;
            let t = x / 147. + i as f32 * 2.5;
            let y =
                322. + 21. * i as f32 + 18. * t.sin() + 11. * (t * 2.4).cos() + 5. * (t * 8.).sin();
            V(x, y)
        });
        ridge[41] = V(1280., horizon);
        ridge[42] = V(0., horizon);
        p.cut(ridge, coast);
    }
    for i in 0..146 {
        let x = ((i * 433) % 1307) as f32;
        let y = horizon + ((i * 127) % 263) as f32;
        let size = 15. + ((i * 89) % 115) as f32;
        let light = if i % 3 == 0 {
            mix(hill, dusk, 0.39)
        } else {
            mix(amber, sun, 0.49)
        };
        p.cut(
            [
                V(x - size, y),
                V(x, y - 1.),
                V(x + size * 0.35, y),
                V(x - 9., y + 1. + (i % 2) as f32),
            ],
            light,
        );
    }
    for i in 0..36 {
        let y = horizon + 5. + 6. * i as f32;
        let x = 909. + (i as f32 * 7.73).sin() * 34.;
        let r = (102. - i as f32 * 2.) * aspect;
        p.cut(
            [
                V(x - r, y),
                V(x + r, y - 1.),
                V(x + r * 0.3, y + 3.),
                V(x - r * 0.75, y + 2.),
            ],
            mix(sun, amber, i as f32 / 43.),
        );
    }
    for side in [1., -1.] {
        bank(
            &mut p,
            |x, y| V(if side > 0. { x } else { 1280. - x }, y + side * 13.),
            419.,
            mix(dusk, ink, 0.38),
        );
    }
    p.cut(
        [
            V(0., 543.),
            V(145., 616.),
            V(319., 631.),
            V(481., 662.),
            V(782., 651.),
            V(1190., 598.),
            V(1280., 573.),
            V(1280., 720.),
            V(0., 720.),
        ],
        ink,
    );
    p.layer(o)
}

fn bank(p: &mut Paper, at: impl Fn(f32, f32) -> V, y: f32, colour: Ink) {
    p.cut(
        [
            at(0., y - 43.),
            at(134., y - 14.),
            at(188., y - 15.),
            at(310., y + 8.),
            at(167., y + 6.),
            at(48., y + 29.),
            at(0., y + 34.),
        ],
        colour,
    );
    for i in 0..22 {
        let x = 5. + (i * 59 % 215) as f32;
        let length = (1. - x / 285.) * (67. + (i * 83 % 185) as f32);
        let tip = x + (i as f32 * 4.54).sin() * 34.;
        let base = at(x, y);
        p.strip(base, at(tip, y - length), 2.4, colour);
        p.cut(
            [
                base,
                at(x + 7., y - length * 0.52),
                at(tip + 34., y - length * 0.8),
                at(x + 12., y - length * 0.48),
            ],
            colour,
        );
        p.cut(
            [
                base,
                at(x - 13., y - length * 0.33),
                at(tip - 31., y - length * 0.61),
                at(x - 10., y - length * 0.38),
            ],
            colour,
        );
        if i % 3 == 0 {
            p.strip(
                at(tip, y - length),
                at(tip - 4., y - length - 27.),
                7.,
                colour,
            );
        }
    }
}

// Round each edge independently, including on fractional outputs. Map
// the pins from a fixed device origin so a moving crop cannot slide a
// planted foot by a fraction of a pixel.
fn native(grid: OutputGrid, origin: V, low: V, high: V) -> (Paper, Rect) {
    let o = grid.output;
    let scale = Stage::scale(grid);
    let x = (origin.0 + scale * low.0).floor().max(0.) as i32;
    let y = (origin.1 + scale * low.1).floor().max(0.) as i32;
    let width = ((origin.0 + scale * high.0).ceil() as i32).min(o.width) - x;
    let height = ((origin.1 + scale * high.1).ceil() as i32).min(o.height) - y;
    let l = grid.device_offset(x);
    let t = grid.device_offset(y);
    let w = grid.device_offset(x + width) - l;
    let h = grid.device_offset(y + height) - t;
    let unit = grid.scale() * scale;
    let paper = Paper::new(
        w as usize,
        h as usize,
        (V(l as f32, t as f32) - origin * grid.scale()) * unit.recip(),
        V(w as f32, h as f32) * unit.recip(),
    );
    (
        paper,
        Rect {
            x: o.x + x,
            y: o.y + y,
            width,
            height,
        },
    )
}

// Five small, stationary native cuts put a sharp edge on the nearer
// silhouettes. Their size follows the actor, even on a very wide display.
pub(super) fn wings(grid: OutputGrid, spec: &Puppet) -> Vec<RasterSceneElement> {
    let o = grid.output;
    let [ink, dusk, _, sun, hill, _, _, trim] = spec.colours.map(|c| c.to_rgba());
    let mut layers = Vec::with_capacity(5);
    let water = o.height as f32 * 0.78;
    for side in [1., -1.] {
        let left = side > 0.;
        let edge = if left { 0. } else { o.width as f32 };
        let (mut p, rect) = native(
            grid,
            V(edge, 0.),
            V(if left { 0. } else { -256. }, 0.),
            V(if left { 256. } else { 0. }, 235.),
        );
        let at = |x: f32, y: f32| V(x * side, y + side * 13.);
        let heights = if left {
            [86., 139., 111.]
        } else {
            [95., 147., 77.]
        };
        for (x, length) in [62., 146., 230.].into_iter().zip(heights) {
            let c = at(x, length);
            p.strip(at(x, -18.), c, 2., ink);
            p.oval(c, 18., 27., ink);
            p.oval(c, 15., 23., trim);
            p.oval(c, 9., 20., sun);
            for y in [-19., -10., 0., 10., 19.] {
                p.strip(c + V(-14., y), c + V(14., y), 2., hill);
            }
            p.strip(c + V(0., 24.), c + V(0., 44.), 3., ink);
            p.oval(c + V(0., 44.), 3.2, 3.2, trim);
        }
        layers.push(p.layer(rect));
        let (mut p, rect) = native(
            grid,
            V(edge, water),
            V(if left { 0. } else { -325. }, -248.),
            V(if left { 325. } else { 0. }, 118.),
        );
        bank(&mut p, at, 44., ink);
        layers.push(p.layer(rect));
    }
    let (mut p, rect) = native(
        grid,
        V(o.width as f32 * 0.5, water),
        V(-380., -26.),
        V(380., 28.),
    );
    // Anchor each patch of reflected light to a different depth, so
    // the feet have a stationary reference as the puppet crosses them.
    for (x, y, r) in [
        (-322., -12., 32.),
        (-205., 17., 46.),
        (-89., -20., 24.),
        (-14., 11., 29.),
        (83., -8., 34.),
        (151., 20., 27.),
        (220., -15., 43.),
        (304., 13., 52.),
    ] {
        let c = V(x, y);
        p.cut(
            [
                c + V(-r, 0.),
                c + V(-r * 0.3, -1.8),
                c + V(r, 0.),
                c + V(-r * 0.15, 1.2),
            ],
            sun,
        );
        p.cut(
            [
                c + V(-r * 0.25, 5.),
                c + V(r * 0.1, 3.8),
                c + V(r * 0.62, 5.),
                c + V(r * 0.2, 6.),
            ],
            dusk,
        );
    }
    layers.push(p.layer(rect));
    layers
}

fn fold(p: &mut Paper, a: V, b: V, radii: [f32; 2], bow: f32, ink: Ink) {
    let d = b - a;
    let n = d.normal() * d.length().max(1.).recip();
    let [start, end] = radii;
    p.cut::<22>(
        std::array::from_fn(|i| {
            let t = if i < 11 { i } else { 21 - i } as f32 * 0.1;
            let edge = (start + (end - start) * t) * if i < 11 { 1. } else { -1. };
            a + d * t + n * (edge + 4. * bow * t * (1. - t))
        }),
        ink,
    );
}

fn heron(p: &mut Paper, pose: Pose, spec: &Puppet) {
    let [ink, dusk, _, sun, _, paper, shade, trim] = spec.colours.map(|c| c.to_rgba());
    let gold = mix(trim, sun, 0.45);
    let cream = mix(shade, paper, 0.62);
    let face = pose.facing;
    let hip = pose.hip;
    let elbow = pose.arm.joint;
    let neck = pose.arm.root;
    let head = pose.arm.tip;
    // Horizontal cuts in the reflection fix a visible waterline beneath
    // each supporting ankle. Airborne toes cast a thinner, separate mark.
    for leg in pose.legs {
        let x = leg.tip.0;
        let y = -leg.tip.1;
        let glint = V(x, 3.);
        p.oval(glint, 33. - 0.65 * y, 3., dusk);
        p.oval(glint, 27. - 0.65 * y, 1.6, sun);
        p.strip(V(x - 16., 10.), V(x + 21., 10.), 1.6, ink);
        p.strip(V(x + 4., 16.), V(x + 15., 16.), 2., dusk);
        p.strip(V(x - 6., 21.), V(x + 8., 21.), 1.3, sun);
    }
    for (i, leg) in pose.legs.iter().enumerate() {
        let knee = leg.joint;
        let ankle = leg.tip;
        let colour = if i == 0 { dusk } else { ink };
        fold(p, hip, knee, [6., 3.1], 0., colour);
        fold(p, knee, ankle, [3.7, 2.3], 0., colour);
        p.oval(knee, 4.9, 4.7, colour);
        p.oval(knee, 1.8, 1.8, gold);
        let face = pose.toes[i];
        let toe = ankle + V(face * 21., 1.);
        p.cut(
            [
                ankle + V(-7. * face, 1.),
                ankle + V(0., -4.),
                toe,
                ankle + V(5. * face, 2.),
            ],
            colour,
        );
        p.strip(ankle, ankle + V(16. * face, 4.), 1.9, colour);
        p.strip(
            knee + V(1., 5.),
            ankle + V(1., -3.),
            1.,
            if i == 0 { shade } else { trim },
        );
    }

    for (border, colour) in [(2.8, ink), (0., paper)] {
        fold(p, neck, elbow, [17. + border, 9. + border], 10., colour);
        fold(p, elbow, head, [9. + border, 7. + border], -10., colour);
        p.oval(elbow, 9. + border, 9. + border, colour);
    }
    fold(p, neck + V(-5., 0.), elbow, [6., 2.], 9., shade);
    fold(p, elbow, head + V(-3., 2.), [2., 3.], -11., cream);
    p.oval(elbow, 4., 4., trim);
    p.oval(elbow, 2., 2., sun);

    // During a turn the breast stays full while the tail and wings
    // foreshorten. The broad flight feathers are separate paper facets.
    let body = |x: f32, y: f32| hip + V(x * face, y + x * pose.tilt - 12.);
    p.oval(hip + V(0., -14.), 55., 38., ink);
    p.oval(hip + V(0., -14.), 52., 35., shade);
    p.cut(
        [
            body(-106., 26.),
            body(-64., -11.),
            body(-28., -36.),
            body(19., -36.),
            body(49., -47.),
            body(61., -6.),
            body(54., 17.),
            body(29., 34.),
            body(-14., 38.),
            body(-69., 20.),
        ],
        ink,
    );
    p.cut(
        [
            body(-86., 21.),
            body(-29., -32.),
            body(18., -32.),
            body(47., -43.),
            body(58., -7.),
            body(50., 17.),
            body(28., 31.),
            body(-10., 34.),
            body(-55., 16.),
        ],
        paper,
    );
    p.cut(
        [
            body(-72., 14.),
            body(16., 19.),
            body(47., 14.),
            body(24., 29.),
            body(-9., 34.),
        ],
        cream,
    );
    p.cut(
        [
            body(53., -29.),
            body(39., -7.),
            body(42., 29.),
            body(58., 47.),
            body(52., 22.),
            body(57., 30.),
            body(55., 8.),
            body(68., 21.),
        ],
        paper,
    );
    p.cut(
        [
            body(-113., 15.),
            body(-74., -15.),
            body(-42., -34.),
            body(-20., -44.),
            body(9., -42.),
            body(31., -25.),
            body(32., -5.),
            body(16., 9.),
            body(-42., 26.),
            body(-84., 32.),
            body(-70., 18.),
        ],
        ink,
    );
    p.cut(
        [
            body(-103., 11.),
            body(-48., -27.),
            body(-19., -40.),
            body(9., -37.),
            body(27., -23.),
            body(25., -4.),
            body(-34., 12.),
        ],
        dusk,
    );
    p.cut(
        [
            body(-77., 22.),
            body(-14., -6.),
            body(29., -17.),
            body(26., 0.),
            body(2., 10.),
        ],
        shade,
    );
    p.cut(
        [
            body(-88., 7.),
            body(-50., -23.),
            body(-19., -40.),
            body(7., -37.),
            body(28., -22.),
            body(-23., -13.),
        ],
        cream,
    );
    p.cut(
        [
            body(-73., 0.),
            body(-24., -34.),
            body(0., -35.),
            body(-12., -24.),
        ],
        paper,
    );
    for i in 0..4 {
        let r = i as f32 * 9.;
        p.cut(
            [
                body(-84. + r, 10. + r * 0.53),
                body(7., -18. + r * 0.65),
                body(-32. + r, 1. + r * 0.57),
            ],
            if i == 1 { gold } else { ink },
        );
    }
    p.oval(body(15., -21.), 7., 7., ink);
    p.oval(body(15., -21.), 4.7, 4.7, gold);
    p.oval(body(15., -21.), 1.8, 1.8, trim);

    let (sin, cos) = pose.pitch.sin_cos();
    let at = |x: f32, y: f32| head + V((x * cos - y * sin) * face, x * sin + y * cos);
    p.oval(head, 22., 16., ink);
    p.oval(head, 19., 13., paper);
    p.cut(
        [
            at(-64., 11.),
            at(-28., -10.),
            at(-7., -18.),
            at(13., -15.),
            at(24., -3.),
            at(-5., -5.),
            at(-31., 0.),
        ],
        ink,
    );
    p.cut(
        [at(-58., 23.), at(-25., 0.), at(-8., -6.), at(-15., 0.)],
        ink,
    );
    p.cut(
        [
            at(-21., -9.),
            at(-4., -16.),
            at(9., -14.),
            at(18., -8.),
            at(-5., -10.),
        ],
        paper,
    );
    p.cut([at(14., -7.), at(95., 0.), at(16., 9.), at(7., 0.)], ink);
    p.cut([at(16., -5.), at(86., 0.), at(11., 0.)], gold);
    p.cut([at(12., 1.), at(77., 1.), at(18., 6.)], trim);
    let eye = at(6., -3.);
    p.oval(eye, 7., 7., ink);
    p.oval(eye, 5., 5., sun);
    p.oval(eye + V(face * 1.6, pose.pitch * 1.6), 2.7, 2.7, ink);
    p.oval(eye + V(0., -2.), 1., 1., paper);
}

pub(super) fn figure(grid: OutputGrid, spec: &Puppet, pose: Pose) -> RasterSceneElement {
    let o = grid.output;
    let origin = V(o.width as f32 * 0.5, o.height as f32 * 0.78);
    let head = pose.arm.tip;
    let joint = pose.arm.joint;
    let left = (pose.hip.0 - 119.).min(head.0 - 102.).min(joint.0 - 32.);
    let right = (pose.hip.0 + 119.).max(head.0 + 102.).max(joint.0 + 32.);
    let top = (pose.hip.1 - 78.).min(joint.1 - 32.).min(head.1 - 83.);
    // At most 119 + 43 + 224 + 102 units wide and 152 + 32 + 224 +
    // 83 + 27 tall, at 1.5 device pixels per unit plus edge rounding.
    let (mut p, rect) = native(grid, origin, V(left, top), V(right, 27.));
    debug_assert!(p.width <= 752 && p.height <= 800);
    heron(&mut p, pose, spec);
    p.layer(rect)
}
