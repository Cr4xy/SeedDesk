//! An opaque estuary wash, a sharp setting sun, and a small set of shared
//! wing poses. Motion changes placements, never the images behind them.
use super::*;

type Ink = [u8; 4];
type Image = Arc<RasterImage>;

fn mix(a: Ink, b: Ink, t: f32) -> Ink {
    let t = t.clamp(0., 1.);
    let mut c = a;
    for k in 0..3 {
        c[k] = (a[k] as f32 + (b[k] as f32 - a[k] as f32) * t + 0.5) as u8;
    }
    c
}

fn image(width: u32, height: u32, mut sample: impl FnMut(f32, f32) -> Ink) -> Image {
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            pixels.extend(sample(
                (x as f32 + 0.5) / width as f32,
                (y as f32 + 0.5) / height as f32,
            ));
        }
    }
    Arc::new(RasterImage {
        width,
        height,
        id: raster_image_identity(width, height, &pixels),
        pixels: pixels.into(),
    })
}

fn layer(image: Image, rectangle: SceneRect) -> RasterSceneElement {
    RasterSceneElement {
        image,
        rectangle,
        pointer_opaque: false,
        solid_elements_before: 0,
    }
}

fn covered(ink: Ink, amount: f32) -> Ink {
    let a = amount.clamp(0., 1.);
    ink.map(|v| (v as f32 * a + 0.5) as u8)
}

fn estuary(grid: OutputGrid, spec: &Flock) -> [RasterSceneElement; 2] {
    let [dusk, peach, sun, water, bank, _, _] = spec.colours.map(|c| c.to_rgba());
    let w = grid.device_offset(grid.output.width);
    let h = grid.device_offset(grid.output.height);
    let aspect = w as f32 / h as f32;
    let horizon = 0.56 + 0.29 * spec.sky as f32 / 1000.;
    let sx = 0.71;
    let sy = horizon - 0.086;
    let radius = (w.min(h) as f32 * 0.065).min(128.);
    let side = radius.ceil() as i32 * 2;
    let disc = image(side as u32, side as u32, |x, y| {
        let distance = ((2. * x - 1.).powi(2) + (2. * y - 1.).powi(2)).sqrt();
        covered(
            mix(sun, peach, 0.42 * y * y),
            0.5 + radius * (1. - distance),
        )
    });
    let disc = layer(
        disc,
        grid.device_rect(
            (sx * w as f32) as i32 - side / 2,
            (sy * h as f32) as i32 - side / 2,
            side,
            side,
        ),
    );
    let mut heights = [[0.; 3]; 256];
    for (i, ridges) in heights.iter_mut().enumerate() {
        let x = i as f32 / 256.;
        for (j, r) in ridges.iter_mut().enumerate() {
            let u = x * 13. + j as f32 * 4.;
            *r = horizon + 0.036 * j as f32
                - (x - sx).abs()
                    * (0.15 + 0.047 * u.sin() + 0.024 * (2.7 * u).sin() + 0.009 * (6.3 * u).cos())
                - 0.009;
        }
    }
    let sky = image(256, 192, |x, y| {
        let dx = (x - sx) * aspect;
        let u = y / horizon;
        let glow = 1. / (1. + 4.2 * dx * dx + 13. * (y - sy).powi(2));
        let mut c = mix(dusk, peach, 1.0 - (1. - u).max(0.).powi(2));
        c = mix(c, sun, glow * 0.7);
        let streak = y - 0.037 * x + 0.012 * (x * 9.).sin();
        let cloud = (0.8 - (streak * 83. + x * 5.).sin().abs() * 1.3).max(0.);
        c = mix(
            c,
            sun,
            cloud * (0.6 - 2.4 * x).max(0.) * (1. - (y - 0.41).abs() * 5.).max(0.),
        );
        let ridges = heights[(x * 256.) as usize];
        for (i, depth) in ridges.into_iter().enumerate() {
            if y > depth && y < horizon + 0.012 * i as f32 {
                c = mix(bank, peach, 0.62 - 0.217 * i as f32 + 0.11 * glow);
            }
        }
        if y >= horizon {
            let depth = (y - horizon) / (1. - horizon);
            let wind = (y * 1701.).sin();
            let line = (x * 37. + y * 903. + wind * 8.).sin();
            let reflection = (1. - (dx + wind * 0.031).abs() * (9. + 5. * line)).max(0.);
            c = mix(water, peach, 0.84 - depth + 0.061 * line);
            c = mix(c, sun, reflection * (0.91 + wind * 0.21));
            let bend = (depth * 7.).sin() * 0.11;
            let channel = (x - 0.63 - bend).abs();
            let shore = channel + 0.058 * line + 0.10 * wind;
            if shore > 0.61 - depth * 0.5 {
                c = mix(bank, water, 0.96 - depth);
            }
            if shore > 0.84 - depth * 0.59 || depth > 0.96 - 0.25 * channel {
                c = bank;
            }
        }
        c
    });
    [disc, layer(sky, SceneRect::from_logical(grid.output))]
}

const POSES: usize = 11;

fn wings(span: u32, ink: Ink, tip: Ink, beat: f32) -> Image {
    let height = (span * 3).div_ceil(4);
    image(span, height, |x, y| {
        let w = (2. * x - 1.).abs();
        let v = (y - 0.54) * 1.5;
        let center = -0.21 * (w * 3.8).sin() - 0.57 * beat * w * w;
        let wing = (0.137 + 0.061 * (w * 4.).sin()) * (1. - w * w);
        let head = 0.112 - 0.57 * (v + 0.01).abs() - w;
        let tail = (0.036 - (w - 0.42 * (v - 0.075)).abs())
            .min(v - 0.053)
            .min(0.24 - v);
        let distance = (wing - (v - center).abs()).max(head).max(tail);
        // The larger traveller has a pale leading edge and dipped
        // primaries. Its identity stays visible high in the dark sky.
        let leading = v < center - wing * 0.55;
        covered(
            if w > 0.69 || leading { tip } else { ink },
            0.5 + distance * span as f32 * 0.48,
        )
    })
}

pub(super) struct Art {
    pub layers: Vec<RasterSceneElement>,
    poses: [Vec<Image>; 2],
    pub pad: f32,
}

impl Art {
    pub fn new(grid: OutputGrid, spec: &Flock) -> Self {
        let span = (grid.device_offset(grid.output.width) as f32 * 0.024)
            .round()
            .clamp(16., 54.) as u32;
        let traveller = (span * 4 / 3).min(68);
        let colours = spec.colours.map(|c| c.to_rgba());
        let poses = [
            (span, colours[5], colours[5]),
            (traveller, colours[6], colours[2]),
        ]
        .map(|(size, ink, tip)| {
            (0..POSES)
                .map(|i| wings(size, ink, tip, i as f32 * 2. / (POSES - 1) as f32 - 1.))
                .collect()
        });
        let mut layers = Vec::with_capacity(spec.formation.len() + 2);
        layers.extend(estuary(grid, spec));
        Self {
            layers,
            poses,
            pad: (traveller as f32 * 0.5 + 4.) / grid.scale(),
        }
    }
    pub fn place(&mut self, grid: OutputGrid, cast: &flight::Cast) {
        let size = cast.birds.len();
        if self.layers.len() == 2 {
            self.layers
                .splice(0..0, std::iter::repeat_n(self.layers[0].clone(), size));
        }
        let output = grid.output;
        let width = grid.device_offset(output.width);
        let height = grid.device_offset(output.height);
        for (i, bird) in cast.birds.iter().enumerate() {
            let pose =
                ((bird.beat.clamp(-1., 1.) + 1.) * 0.5 * (POSES - 1) as f32).round() as usize;
            let sprite = &self.poses[usize::from(i == 0)][pose];
            let w = sprite.width as i32;
            let h = sprite.height as i32;
            let x = ((bird.p.x - output.x as f32) * grid.scale()).round() as i32 - w / 2;
            let y = ((bird.p.y - output.y as f32) * grid.scale()).round() as i32 - h / 2;
            self.layers[i] = layer(
                sprite.clone(),
                grid.device_rect(x.clamp(0, width - w), y.clamp(0, height - h), w, h),
            );
        }
    }
}
