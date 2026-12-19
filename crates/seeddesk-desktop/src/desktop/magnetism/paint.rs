//! Fine metalwork instruments at device resolution: dials, needles, pole caps,
//! and steel chain links. The smoky glass, oriented iron filings, and glowing
//! magnetic flux lines render natively per display pixel via
//! `NodeKind::MagneticField`.
use super::{
    field::{Field, V},
    *,
};
use std::f32::consts::PI;

type Ink = [u8; 4];
type Image = Arc<RasterImage>;

fn mix(a: Ink, b: Ink, t: f32) -> Ink {
    let amount = (t.clamp(0., 1.) * 256. + 0.5) as u16;
    std::array::from_fn(|i| {
        ((u16::from(a[i]) * (256 - amount) + u16::from(b[i]) * amount + 128) >> 8) as u8
    })
}

fn image(w: usize, h: usize, pixels: Vec<Ink>) -> Image {
    let pixels = pixels.into_flattened();
    let (width, height) = (w as u32, h as u32);
    Arc::new(RasterImage {
        id: raster_image_identity(width, height, &pixels),
        width,
        height,
        pixels: pixels.into(),
    })
}

fn tile(w: usize, h: usize, mut pixel: impl FnMut(V) -> Ink) -> Image {
    let mut pixels = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            pixels.push(pixel(V(
                x as f32 + 0.5 - w as f32 * 0.5,
                y as f32 + 0.5 - h as f32 * 0.5,
            )));
        }
    }
    image(w, h, pixels)
}

fn line(p: V, a: V, b: V) -> f32 {
    let d = b - a;
    let t = ((p - a).dot(d) / d.dot(d)).clamp(0., 1.);
    (p - (a + d * t)).length()
}

// A milled double bezel. The minute and quarter marks are cut radially
// into the lip, leaving the dark centre clear for the jewel and needle.
fn dial(spec: &Magnetism, radius: f32) -> Image {
    let brass = spec.brass.to_rgba();
    let glass = spec.glass.to_rgba();
    let side = (radius * 2.8).ceil() as usize;
    let scale = radius / 34.;
    tile(side, side, |p| {
        let d = p.length();
        let r = d / scale;
        if r > 47. {
            return [0; 4];
        }
        let reflection = ((p.0 - p.1) / radius).abs().min(1.);
        let metal = mix(
            mix(brass, [255; 4], 0.46),
            mix(glass, brass, 0.45),
            reflection,
        );
        let mut c = mix(glass, metal, (0.18 - 0.006 * r).max(0.));
        if r > 29. {
            let a = p.1.atan2(p.0) * (24. / PI);
            let tick = a.round();
            let start = if tick as i32 % 4 == 0 { 30. } else { 34. };
            c = mix(
                c,
                brass,
                (0.6 + (r - start) * scale).min(1.1 - (a - tick).abs() * 4.6 * scale),
            );
            c = mix(c, glass, (r - 37.) * scale);
            c = mix(c, metal, 0.5 + (1.2 - (r - 40.).abs()) * scale);
            c = mix(c, metal, 0.5 + (0.5 - (r - 44.).abs()) * scale);
        }
        mix([0; 4], c, 0.5 + (46. - r) * scale)
    })
}

fn needle(spec: &Magnetism, radius: f32, field: V) -> Image {
    let scale = radius / 34.;
    let direction = field.direction();
    let brass = spec.brass.to_rgba();
    let steel = spec.iron.to_rgba();
    let glass = spec.glass.to_rgba();
    // The probe cannot resolve a direction at zero torque. Leave only its
    // pivot and fade in the full needle as a definite direction emerges.
    let intensity = (field.length() * 18.).min(1.);
    // A horizontal or vertical needle occupies a much narrower rectangle
    // than its dial. Hash only what can contain the blade and pivot.
    let axis = direction.unwrap_or_default();
    let span = |component: f32| {
        let half = (component.abs() * radius + 2.).max(7. * scale + 1.);
        2 * half.ceil() as usize
    };
    tile(span(axis.0), span(axis.1), |p| {
        let d = p.dot(p);
        let mut c = [0; 4];
        if let Some(u) = direction {
            let along = p.dot(u);
            let across = p.dot(u.across());
            let edge = 5.7 * scale * (1. - along.abs() / radius) - across.abs();
            if edge > -1.8 && along.abs() < radius {
                let enamel = if along > radius * 0.35 {
                    spec.north.to_rgba()
                } else if along > 0. {
                    brass
                } else {
                    steel
                };
                let light = mix(
                    mix(glass, enamel, 0.58),
                    mix(enamel, [255; 4], 0.22),
                    0.5 - across,
                );
                let body = mix(brass, light, edge + 0.47);
                c = mix(
                    c,
                    mix(glass, body, edge + 0.75),
                    intensity * (edge + 1.8).min(1.),
                );
            }
        }
        if d < (8. * scale).powi(2) {
            let r = d.sqrt() / scale;
            let stud = mix(
                mix(brass, glass, 0.65),
                mix(brass, [255; 4], 0.67),
                0.45 - (p.0 + p.1) / (7. * scale),
            );
            let mut jewel = mix(glass, stud, (5.2 - r) * scale);
            jewel = mix(jewel, glass, 0.5 + (2.5 - r) * scale);
            jewel = mix(jewel, brass, 0.5 + (1.3 - r) * scale);
            c = mix(c, jewel, 0.5 + (6.4 - r) * scale);
        }
        c
    })
}

// Each end is a short, enamelled bar clamped to the outside margin.
// The stamped letters keep polarity legible independently of colour.
fn cap(spec: &Magnetism, scale: f32, outward: V, sign: f32) -> Image {
    let enamel = if sign > 0. { spec.north } else { spec.south }.to_rgba();
    let brass = spec.brass.to_rgba();
    let glass = spec.glass.to_rgba();
    let vertical = outward.1 != 0.;
    let (w, h) = if vertical { (69., 30.) } else { (30., 69.) };
    tile(
        (w * scale).ceil() as usize,
        (h * scale).ceil() as usize,
        |p| {
            let q = p * scale.recip();
            let x = q.dot(outward);
            let y = q.dot(outward.across());
            let inset = (14. - x.abs())
                .min(33. - y.abs())
                .min((43. - x.abs() - y.abs()) * 0.707);
            if inset < -0.5 {
                return [0; 4];
            }
            let shine = (0.86 - (x + 5.).abs() * 0.07).max(0.);
            let mut c = mix(glass, brass, (inset - 1.) * scale);
            c = mix(
                c,
                mix(glass, enamel, 0.58 + shine * 0.51),
                (inset - 3.) * scale,
            );
            if y.abs() > 18. {
                c = mix(c, brass, 0.5 + (1. - (y.abs() - 21.).abs()) * scale);
                let pin = (V(x, y.abs() - 26.)).length();
                c = mix(c, glass, (3. - pin) * scale);
                c = mix(c, brass, (2. - pin) * scale);
            }
            let glyph = if sign > 0. {
                line(q, V(-4., 7.), V(-4., -7.))
                    .min(line(q, V(-4., -7.), V(4., 7.)))
                    .min(line(q, V(4., 7.), V(4., -7.)))
            } else {
                let a = V(q.0, q.1.abs());
                let flat = line(a, V(-4., 7.), V(4., 7.)).min(line(a, V(-4., 0.), V(4., 0.)));
                flat.min(line(V(q.0 * q.1.signum(), q.1.abs()), V(4., 0.), V(4., 7.)))
            };
            c = mix(c, glass, 0.5 + (2.1 - glyph) * scale);
            c = mix(c, [255; 4], 0.5 + (1. - glyph) * scale);
            mix([0; 4], c, 0.5 + inset * scale)
        },
    )
}

// A little hand-filed steel chain link, reused along a traced path. Bound
// its length in device pixels and cache the different directions. The
// underlying glow follows the unquantised tangent.
fn link(spec: &Magnetism, angle: f32, length: f32) -> Image {
    let tangent = V(angle.cos(), angle.sin());
    let side = (length + 4.).ceil() as usize;
    let iron = spec.iron.to_rgba();
    let light = spec.filament.to_rgba();
    let glass = spec.glass.to_rgba();
    tile(side, side, |p| {
        let u = p.dot(tangent);
        let y = p.dot(tangent.across());
        // A dark lower edge catches the light even over the bright core.
        // Fine splinters on the flanks turn with the same local tangent.
        let core = V((u.abs() - 0.34 * length).max(0.), y).length();
        let a = V(((u + 0.15 * length).abs() - 0.17 * length).max(0.), y + 4.3).length();
        let b = V(((u - 0.13 * length).abs() - 0.20 * length).max(0.), y - 5.7).length();
        let silver = mix(iron, light, 0.54 - 0.61 * y);
        let sliver = mix([0; 4], iron, 1.1 - a.min(b));
        mix(sliver, mix(glass, silver, 1.94 - core), 2.45 - core)
    })
}

const ANGLES: usize = 36;
// Per display reserve room for up to 16 poles and 9 two-piece probes.
// Round the remainder down to a multiple of nine lanes.
const LINKS: usize =
    (retained_scene::MAX_BACKGROUND_RASTERS / MAX_OUTPUTS - (2 * MAX_WINDOWS + 18)) / 9 * 9;

#[derive(Clone)]
pub(super) struct Instruments {
    grid: OutputGrid,
    radius: f32,
    dial: Image,
    step: f32,
    links: Vec<Image>,
    caps: Vec<(V, f32, Image)>,
}

impl Instruments {
    // Share only window-independent tooling across identical displays.
    // All placements and needle pixels are built for this plate alone.
    pub fn for_output(grid: OutputGrid, spec: &Magnetism, peer: Option<&Self>) -> Self {
        if let Some(peer) = peer.filter(|p| {
            p.grid.scale_percent == grid.scale_percent
                && p.grid.output.width == grid.output.width
                && p.grid.output.height == grid.output.height
        }) {
            return Self {
                grid,
                ..peer.clone()
            };
        }
        Self::new(grid, spec)
    }

    pub fn new(grid: OutputGrid, spec: &Magnetism) -> Self {
        let scale = grid.scale();
        let radius = (f32::from(spec.needle) * scale).min(40.);
        let short = grid.output.width.min(grid.output.height) as f32;
        let step = (short / 54.).clamp(11., 21.) / scale.sqrt();
        let length = (step * scale).min(20.);
        let links = (0..ANGLES)
            .map(|i| link(spec, i as f32 * PI / ANGLES as f32, length))
            .collect();
        use seeddesk_ui::appearance::theme::magnetism::Axis;
        let directions: &[V] = match spec.axis {
            Axis::Aspect => &[V(1., 0.), V(-1., 0.)],
            Axis::East => &[V(1., 0.)],
            Axis::South => &[V(0., 1.)],
        };
        let mut caps = Vec::new();
        for &axis in directions {
            for sign in [1., -1.] {
                let outward = axis * sign;
                caps.push((outward, sign, cap(spec, scale.min(1.5), outward, sign)));
            }
        }
        Self {
            grid,
            radius,
            dial: dial(spec, radius),
            step,
            links,
            caps,
        }
    }

    fn place(&self, layers: &mut Vec<RasterSceneElement>, centre: V, image: &Image) {
        let grid = self.grid;
        let (w, h) = (image.width as i32, image.height as i32);
        let V(x, y) = centre * grid.scale();
        let (left, top) = (
            (x - w as f32 * 0.5).round() as i32,
            (y - h as f32 * 0.5).round() as i32,
        );
        if left < 0
            || top < 0
            || left > grid.device_offset(grid.output.width) - w
            || top > grid.device_offset(grid.output.height) - h
        {
            return;
        }
        let mut rect = grid.device_rect(left, top, w, h);
        let bounds = SceneRect::from_logical(grid.output);
        rect.width = rect.width.min(bounds.x + bounds.width - rect.x);
        rect.height = rect.height.min(bounds.y + bounds.height - rect.y);
        layers.push(RasterSceneElement {
            rectangle: rect,
            image: Arc::clone(image),
            solid_elements_before: 0,
            pointer_opaque: false,
        });
    }

    pub fn step(&self) -> f32 {
        self.step
    }

    pub fn draw(
        &self,
        spec: &Magnetism,
        frames: &[Rect],
    ) -> (Vec<RasterSceneElement>, Vec<seeddesk_scene::MagneticDipole>) {
        let field = Field::new(spec, frames);
        let w = self.grid.output.width as f32;
        let h = self.grid.output.height as f32;
        let scale = self.grid.scale();
        let mut layers = Vec::new();
        for &pole in &field.poles {
            if pole.centre.0 < 0. || pole.centre.1 < 0. || pole.centre.0 >= w || pole.centre.1 >= h
            {
                continue;
            }
            if let Some((_, _, cap)) = self
                .caps
                .iter()
                .find(|(axis, sign, _)| *axis == pole.outward && *sign == pole.sign)
            {
                self.place(&mut layers, pole.centre, cap);
            }
        }
        for &[x, y] in &spec.probes {
            let p = V(w * f32::from(x) * 0.01, h * f32::from(y) * 0.01);
            let r = self.dial.width as f32 * 0.5;
            if p.0.min(w - p.0).min(p.1.min(h - p.1)) * scale < r {
                continue;
            }
            self.place(&mut layers, p, &needle(spec, self.radius, field.at(p)));
            self.place(&mut layers, p, &self.dial);
        }
        let per_pole = LINKS / field.poles.len().max(1);
        // A dense arrangement has shorter paths between neighbouring
        // poles. Bound integration work independently of the display area.
        let steps = (240 / field.poles.len().max(1)).min(60);
        for &pole in &field.poles {
            // Concentrate metal along the three axial paths so the two
            // halves of a bridge can meet. Spread a solitary magnet's
            // larger share of links over seven paths.
            let paths = if field.poles.len() == 2 { 7 } else { 3 };
            for lane in -8i32..=8 {
                let mut left = if lane % 2 == 0 && lane.unsigned_abs() < paths {
                    per_pole / paths as usize
                } else {
                    0
                };
                if left == 0 {
                    continue;
                }
                let angle = lane as f32 * 0.192;
                field.trace(pole, angle, self.step, steps, |a, b, power| {
                    let p = (a + b) * 0.5;
                    if p.0 < 0. || p.0 >= w || p.1 < 0. || p.1 >= h {
                        return false;
                    }
                    if power > 0.13 {
                        let tangent = b - a;
                        let angle = tangent.1.atan2(tangent.0);
                        let index = ((angle / PI * ANGLES as f32).round() as i32)
                            .rem_euclid(ANGLES as i32) as usize;
                        self.place(&mut layers, p, &self.links[index]);
                        left -= 1;
                        left > 0
                    } else {
                        true
                    }
                });
            }
        }
        let dipoles = field
            .poles
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| seeddesk_scene::MagneticDipole {
                north: [pair[0].centre.0, pair[0].centre.1],
                south: [pair[1].centre.0, pair[1].centre.1],
            })
            .collect();
        (layers, dipoles)
    }
}
