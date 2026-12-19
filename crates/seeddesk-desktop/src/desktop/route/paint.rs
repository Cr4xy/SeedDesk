//! Native, sparse pieces of track and rolling stock over a small dusk
//! wash. Keep the illustration and the track immutable between switches.
//! The only uploads while rolling are the small vehicle sprites.

use super::*;

type Ink = [u8; 4];
const EAST: V = V(1., 0.);

fn blend(a: Ink, b: Ink, t: f32) -> Ink {
    let mut out = [255; 4];
    for i in 0..3 {
        out[i] = (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t.clamp(0., 1.)) as u8;
    }
    out
}

fn raster(rectangle: SceneRect, width: u32, height: u32, pixels: Vec<u8>) -> RasterSceneElement {
    RasterSceneElement {
        solid_elements_before: 0,
        rectangle,
        pointer_opaque: false,
        image: Arc::new(RasterImage {
            id: raster_image_identity(width, height, &pixels),
            pixels: pixels.into(),
            width,
            height,
        }),
    }
}

struct Tile {
    pixels: Vec<u8>,
    width: i32,
    height: i32,
    scale: f32,
    offset: V,
    rect: SceneRect,
}

impl Tile {
    fn new(grid: OutputGrid, lo: V, hi: V) -> Self {
        let left = grid.device_offset((lo.0.floor() as i32).clamp(0, grid.output.width - 1));
        let top = grid.device_offset((lo.1.floor() as i32).clamp(0, grid.output.height - 1));
        let right = grid.device_offset((hi.0.ceil() as i32).min(grid.output.width));
        let bottom = grid.device_offset((hi.1.ceil() as i32).min(grid.output.height));
        let width = (right - left).max(1);
        let height = (bottom - top).max(1);
        let mut rect = grid.device_rect(left, top, width, height);
        let bounds = SceneRect::from_logical(grid.output);
        rect.width = rect.width.min(bounds.x + bounds.width - rect.x);
        rect.height = rect.height.min(bounds.y + bounds.height - rect.y);
        Self {
            pixels: vec![0; (width * height * 4) as usize],
            width,
            height,
            scale: grid.scale(),
            offset: V(left as f32, top as f32),
            rect,
        }
    }

    fn finish(self) -> RasterSceneElement {
        raster(
            self.rect,
            self.width as u32,
            self.height as u32,
            self.pixels,
        )
    }

    // Oriented rectangles and discs with a one-device-pixel coverage
    // ramp. A fractional movement changes coverage even on straight track.
    fn shape(&mut self, centre: V, direction: V, size: V, ink: Ink, disc: bool) {
        let V(x, y) = centre * self.scale - self.offset;
        let V(rx, ry) = size * (self.scale * 0.5);
        let dx = rx * direction.0.abs() + ry * direction.1.abs() + 1.;
        let dy = rx * direction.1.abs() + ry * direction.0.abs() + 1.;
        let left = ((x - dx) as i32).max(0);
        let right = ((x + dx) as i32).min(self.width);
        for j in ((y - dy) as i32).max(0)..((y + dy) as i32).min(self.height) {
            for i in left..right {
                let p = V(i as f32 + 0.5 - x, j as f32 + 0.5 - y);
                let edge = if disc {
                    rx - p.length()
                } else {
                    (rx - p.dot(direction).abs()).min(ry - p.dot(direction.normal()).abs())
                };
                if edge <= -0.5 {
                    continue;
                }
                let start = ((j * self.width + i) * 4) as usize;
                let pixel = &mut self.pixels[start..start + 4];
                if edge >= 0.5 {
                    pixel.copy_from_slice(&ink);
                } else {
                    let a = ((edge + 0.5) * 255.) as u16;
                    for k in 0..4 {
                        pixel[k] =
                            ((ink[k] as u16 * a + pixel[k] as u16 * (255 - a) + 127) / 255) as u8;
                    }
                }
            }
        }
    }

    fn line(&mut self, a: V, b: V, width: f32, ink: Ink) {
        let delta = b - a;
        self.shape(
            (a + b) * 0.5,
            delta.unit(),
            V(delta.length() + 1., width),
            ink,
            false,
        );
    }

    fn dot(&mut self, p: V, r: f32, ink: Ink) {
        self.shape(p, EAST, V(r * 2., r * 2.), ink, true);
    }

    fn block(&mut self, p: V, size: V, ink: Ink) {
        self.shape(p, EAST, size, ink, false);
    }
}

// A painted valley. The soft gradients are the sole scaled raster.
// All hard edges, sleepers and windows use native output pixels.
fn wash(grid: OutputGrid, spec: &Route) -> RasterSceneElement {
    let [night, sky, dawn, hill, _, _, _, _] = spec.colours.map(|c| c.to_rgba());
    let mut pixels = vec![0; 256 * 160 * 4];
    for x in 0..256 {
        let u = x as f32 / 256.;
        let ridge =
            0.28 + 0.048 * (13. * u).sin() + 0.015 * (47. * u).cos() + 0.012 * (91. * u).sin();
        let shore = 0.356 + 0.036 * (20. * u).cos() + 0.013 * (65. * u).sin();
        let valley = 0.77 + 0.067 * (8. * u).sin() - 0.03 * (19. * u).sin();
        for y in 0..160 {
            let v = y as f32 / 160.;
            let tint = if v < ridge {
                let sunset = (v * 3.75).powi(2) * (1. - (u - 0.4).abs() * 0.86);
                blend(blend(night, sky, v * 6. + 0.17), dawn, sunset)
            } else if v < shore {
                blend(sky, dawn, 0.11 + (v - ridge) * 1.4)
            } else if v < valley {
                blend(hill, night, 0.03 + (v - shore) * 1.65)
            } else {
                blend(blend(night, sky, 0.35), night, (v - valley) * 3.7)
            };
            pixels[(y * 256 + x) * 4..][..4].copy_from_slice(&tint);
        }
    }
    raster(SceneRect::from_logical(grid.output), 256, 160, pixels)
}

fn platform(grid: OutputGrid, point: V, spec: &Route) -> RasterSceneElement {
    let [ink, sky, _, hill, red, mint, lamp, steel] = spec.colours.map(|c| c.to_rgba());
    let mut tile = Tile::new(grid, point - V(121., 135.), point + V(110., 40.));
    let mut block = |x, y, w, h, c| tile.block(point + V(x, y), V(w, h), c);
    // An island platform with struts, a platform edge and a clock tower.
    block(-8., -26., 203., 20., ink);
    block(-8., -26., 198., 13., blend(steel, ink, 0.53));
    block(-8., -19., 198., 2., lamp);
    block(44., -69., 49., 74., ink);
    block(44., -70., 41., 67., blend(red, ink, 0.34));
    block(44., -99., 54., 7., ink);
    block(44., -105., 44., 6., hill);
    block(44., -110., 32., 5., mint);
    block(44., -116., 19., 7., hill);
    block(44., -125., 2., 14., ink);
    block(49., -129., 9., 4., red);
    block(-28., -42., 116., 26., sky);
    for i in 0..7 {
        block(-76. + i as f32 * 15., -41., 10., 14., lamp);
        block(-76. + i as f32 * 15., -41., 11., 1., ink);
    }
    for x in [-93., -57., -21., 15., 51., 87.] {
        block(x, -42., 3., 41., ink);
    }
    block(-3., -59., 194., 9., ink);
    block(-3., -64., 180., 6., red);
    block(-3., -68., 160., 2., lamp);
    block(-3., -55., 192., 2., lamp);
    for x in [-93., -57., -21., 15., 51., 87.] {
        tile.line(point + V(x, -45.), point + V(x + 8., -54.), 2., ink);
        tile.dot(point + V(x + 10., -50.), 2.4, lamp);
    }
    let clock = point + V(44., -82.);
    tile.dot(clock, 14., ink);
    tile.dot(clock, 11., lamp);
    tile.line(clock, clock + V(6., -4.), 2., ink);
    tile.line(clock, clock + V(-3., -8.), 1.6, ink);
    for x in [-108., 99.] {
        tile.line(point + V(x, -15.), point + V(x, -42.), 2., steel);
        tile.dot(point + V(x, -44.), 4., lamp);
    }
    tile.finish()
}

pub(super) fn landscape(grid: OutputGrid, track: &Track, spec: &Route) -> Vec<RasterSceneElement> {
    let [ink, sky, _, hill, red, _, light, steel] = spec.colours.map(|c| c.to_rgba());
    let w = grid.output.width as f32;
    let h = grid.output.height as f32;
    let mut layers = vec![platform(grid, track.at(track.length()), spec)];
    let moon = V(w * 0.32, h * 0.148);
    let mut disc = Tile::new(grid, moon - V(112., 49.), moon + V(124., 51.));
    disc.dot(moon, 34., blend(light, red, 0.08));
    for (x, y, width) in [
        (-39., 17., 83.),
        (-64., 22., 89.),
        (60., 29., 116.),
        (49., 35., 72.),
    ] {
        disc.block(moon + V(x, y), V(width, 3.), blend(sky, red, 0.42));
    }
    layers.push(disc.finish());
    // Clumps of conifers and telegraph poles break the soft silhouettes.
    for n in 0..6 {
        let p = V(
            w * (0.095 + n as f32 * 0.16),
            h * (0.865 + 0.047 * (n as f32 * 4.).sin()),
        );
        let mut tile = Tile::new(grid, p - V(74., 114.), p + V(74., 21.));
        for i in 0..11 {
            let x = (i - 5) as f32 * 12.;
            let tall = 16. + ((i * 17 + n * 23) % 47) as f32;
            let tint = if i % 3 == 0 {
                blend(ink, hill, 0.38)
            } else {
                ink
            };
            let foot = p + V(x, 10. - x.abs() * 0.2);
            tile.line(foot, foot - V(0., tall), 2., tint);
            for tier in 1..=7 {
                let level = tier as f32 / 8.;
                tile.block(
                    foot - V(0., tall * (1. - level * 0.9)),
                    V(1. + tall * level * 0.55, tall * 0.16),
                    tint,
                );
            }
        }
        if n % 2 == 1 {
            tile.block(p - V(28., 49.), V(3., 102.), ink);
            for y in [83., 95.] {
                tile.block(p - V(28., y), V(26., 3.), ink);
                for x in [18., 38.] {
                    tile.block(p - V(x, y + 3.), V(3., 3.), steel);
                }
            }
        }
        layers.push(tile.finish());
    }
    layers.push(wash(grid, spec));
    layers
}

pub(super) fn rails(grid: OutputGrid, track: &Track, spec: &Route) -> Vec<RasterSceneElement> {
    let [ink, sky, _, hill, red, _, light, steel] = spec.colours.map(|c| c.to_rgba());
    let ballast = blend(hill, ink, 0.68);
    let tie = blend(red, sky, 0.59);
    let len = track.length();
    let mut layers = Vec::new();
    for first in (0..len.ceil() as usize).step_by(120) {
        let at = first as f32;
        let last = (at + 120.).min(len);
        let samples: Vec<_> = (0..=20)
            .map(|i| {
                let s = (at + i as f32 * 6.).min(last);
                (track.at(s), track.tangent(s).normal())
            })
            .collect();
        let mut lo = samples[0].0;
        let mut hi = lo;
        for &(p, _) in &samples {
            lo = V(lo.0.min(p.0), lo.1.min(p.1));
            hi = V(hi.0.max(p.0), hi.1.max(p.1));
        }
        let mut tile = Tile::new(grid, lo - V(16., 16.), hi + V(16., 16.));
        for i in 0..20 {
            let (a, n) = samples[i];
            let (b, m) = samples[i + 1];
            if a == b {
                break;
            }
            tile.line(a, b, 22., ballast);
            if i % 2 == 0 {
                tile.line(a - n * 10., a + n * 10., 3.4, tie);
            }
            for sign in [-1., 1.] {
                let p = a + n * (sign * 5.7);
                let q = b + m * (sign * 5.7);
                tile.line(p, q, 3., ink);
                tile.line(p, q, 1.45, steel);
                if i % 2 == 0 {
                    tile.dot(a + n * (sign * 8.), 0.8, light);
                }
            }
        }
        layers.push(tile.finish());
    }
    layers
}

fn car(grid: OutputGrid, trip: &Trip, spec: &Route, index: usize) -> RasterSceneElement {
    let [ink, _, _, hill, red, mint, lamp, steel] = spec.colours.map(|c| c.to_rgba());
    let spacing = f32::from(spec.spacing);
    let s = trip.head - index as f32 * spacing;
    let centre = trip.track.at(s);
    let axis = trip.track.tangent(s);
    let point = |x, y| centre + axis * x + axis.normal() * y;
    let mut tile = Tile::new(grid, centre - V(38., 38.), centre + V(38., 38.));
    for sign in [-1., 1.] {
        if sign > 0. && index != 0 || sign < 0. && index < spec.cars.len() {
            tile.line(
                point(sign * 16., 0.),
                trip.track.at(s + sign * spacing * 0.5),
                3.5,
                ink,
            );
            tile.line(
                point(sign * 16., 0.),
                trip.track.at(s + sign * spacing * 0.5),
                1.4,
                steel,
            );
        }
    }
    let roof = blend(mint, hill, 0.62);
    let warm = blend(red, lamp, 0.57);
    let mut panel = |x, y, w, h, c| tile.shape(point(x, y), axis, V(w, h), c, false);
    panel(0., 1., 44., 15., ink);
    panel(0., 4., 42., 4., red);
    let cargo = index.checked_sub(1).map(|i| spec.cars[i]);
    match cargo {
        None => {
            // Boiler, chimney, dome and a lit cab with a deep overhang.
            panel(5., -4., 31., 14., ink);
            panel(5., -5., 27., 10., roof);
            panel(5., -7., 26., 2., mint);
            panel(17., -4., 3., 14., warm);
            panel(21., -3., 3., 9., red);
            panel(13., -13., 5., 7., ink);
            panel(13., -17., 8., 3., ink);
            panel(13., -15., 6., 2., red);
            panel(2., -11., 6., 5., warm);
            panel(-13., -7., 17., 19., red);
            panel(-13., -9., 13., 10., ink);
            panel(-13., -9., 10., 7., lamp);
            panel(-13., -9., 1.5, 8., ink);
            panel(-13., -17., 21., 3., ink);
            panel(-13., -18., 20., 1., mint);
            panel(1., 2., 41., 1.7, lamp);
            tile.dot(point(22., -6.), 5., warm);
            tile.dot(point(23., -6.), 3.4, lamp);
            for i in 0..3 {
                let p = point(28. + i as f32 * 2., -6.);
                tile.dot(p, 1. - i as f32 * 0.2, lamp);
            }
        }
        Some(Car::Van) => {
            panel(0., -4., 41., 18., red);
            panel(0., -13., 43., 4., ink);
            panel(0., -14., 42., 2., warm);
            for x in [-18., -13., -8., 8., 13., 18.] {
                panel(x, -4., 1.3, 16., blend(ink, red, 0.58));
            }
            panel(0., -3., 13., 16., ink);
            panel(0., -3., 10., 14., red);
            tile.line(point(-5., -9.), point(5., 3.), 1., warm);
            tile.line(point(5., -9.), point(-5., 3.), 1., warm);
        }
        Some(Car::Timber) => {
            for i in 0..3 {
                let y = -9. + i as f32 * 5.;
                panel(0., y, 40., 4.5, blend(red, lamp, 0.32 + i as f32 * 0.15));
                panel(0., y + 1.6, 40., 1., blend(red, ink, 0.5));
            }
            for x in [-14., -8., 8., 14.] {
                panel(x, -4., 1.9, 17., ink);
            }
        }
        Some(Car::Tank) => {
            panel(0., -12., 8., 6., ink);
            panel(0., -4., 27., 17., mint);
            for x in [-12., 12.] {
                tile.dot(point(x, -4.), 8.5, mint);
            }
            tile.line(point(-15., -8.), point(15., -8.), 2., lamp);
            for x in [-10., 10.] {
                tile.line(point(x, -12.), point(x, 4.), 2.4, hill);
            }
        }
        Some(Car::Coach) => {
            panel(0., -4., 41., 20., hill);
            panel(0., -14., 43., 3., steel);
            panel(0., 1., 41., 2., mint);
            for x in [-15., -9., -3., 3., 9., 15.] {
                panel(x, -6., 4., 7., lamp);
            }
            panel(-18., -5., 1.5, 17., ink);
        }
    }
    let wheels: &[f32] = if index == 0 {
        &[-13., -1., 11.]
    } else {
        &[-15., -8., 8., 15.]
    };
    for &x in wheels {
        let radius = if index == 0 { 5.6 } else { 3.8 };
        let p = point(x, 7.);
        tile.dot(p, radius, ink);
        tile.dot(p, radius - 1.6, if index == 0 { red } else { steel });
        tile.dot(p, 1.1, ink);
    }
    if index == 0 {
        let (sine, cosine) = (s / 5.6).sin_cos();
        let crank = |x| point(x + cosine * 2.4, 7. + sine * 2.4);
        tile.line(crank(-13.), crank(11.), 1.8, lamp);
    }
    tile.finish()
}

pub(super) fn vehicles(grid: OutputGrid, trip: &Trip, spec: &Route) -> Vec<RasterSceneElement> {
    (0..=spec.cars.len())
        .map(|i| car(grid, trip, spec, i))
        .collect()
}
