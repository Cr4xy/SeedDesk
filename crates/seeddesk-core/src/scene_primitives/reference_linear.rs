//! Independent double precision linear-light composition oracle. This retains
//! signed premultiplied floating pixels between operations; only `write_srgb`
//! quantizes. The existing RGBA canvas remains the encoded asset/effect oracle.
use super::*;

pub struct LinearCanvas {
    pub pixels: Vec<[f64; 4]>,
    pub size: [u32; 2],
    viewport: SceneRect,
    scale_percent: u32,
}
fn decode(x: f64) -> f64 {
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}
fn encode(x: f64) -> f64 {
    if x <= 0.0031308 {
        x * 12.92
    } else {
        1.055 * x.powf(1. / 2.4) - 0.055
    }
}
fn light(c: [f64; 4]) -> [f64; 4] {
    [
        decode(c[0]) * c[3],
        decode(c[1]) * c[3],
        decode(c[2]) * c[3],
        c[3],
    ]
}
fn source_over(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    std::array::from_fn(|c| a[c] + b[c] * (1. - a[3]))
}
fn sample(pixels: &[[f64; 4]], size: [u32; 2], uv: [f64; 2]) -> [f64; 4] {
    let p = [
        uv[0] * f64::from(size[0]) - 0.5,
        uv[1] * f64::from(size[1]) - 0.5,
    ];
    let lower = p.map(f64::floor);
    let weight = [p[0] - lower[0], p[1] - lower[1]];
    let tap = |dx: f64, dy: f64| {
        let x = (lower[0] + dx).clamp(0., f64::from(size[0] - 1)) as usize;
        let y = (lower[1] + dy).clamp(0., f64::from(size[1] - 1)) as usize;
        pixels[y * size[0] as usize + x]
    };
    mix(
        mix(tap(0., 0.), tap(1., 0.), weight[0]),
        mix(tap(0., 1.), tap(1., 1.), weight[0]),
        weight[1],
    )
}
impl LinearCanvas {
    pub fn from_srgb(canvas: &RgbaCanvas<'_>) -> Result<Self> {
        canvas.validate()?;
        Ok(Self {
            pixels: canvas
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| light(read(p)))
                .collect(),
            size: canvas.size,
            viewport: canvas.viewport,
            scale_percent: canvas.scale_percent,
        })
    }
    pub fn write_srgb(&self, destination: &mut [u8]) -> Result<()> {
        ensure!(
            destination.len() == self.pixels.len() * 4,
            "linear reference output size differs"
        );
        for (out, pixel) in destination
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(&self.pixels)
        {
            let straight = unpremultiply(*pixel);
            write(
                out,
                [
                    encode(straight[0].clamp(0., 1.)),
                    encode(straight[1].clamp(0., 1.)),
                    encode(straight[2].clamp(0., 1.)),
                    straight[3],
                ],
            );
        }
        Ok(())
    }
    fn pixel_width(&self) -> f64 {
        1024. * 100. / f64::from(self.scale_percent)
    }
    fn position(&self, x: u32, y: u32) -> [f64; 2] {
        [
            f64::from(self.viewport.x) + (f64::from(x) + 0.5) * self.pixel_width(),
            f64::from(self.viewport.y) + (f64::from(y) + 0.5) * self.pixel_width(),
        ]
    }
    pub fn draw_shaped_box(&mut self, value: &ShapedBox) -> Result<()> {
        value.validate(&[])?;
        let pixel = self.pixel_width();
        for y in 0..self.size[1] {
            for x in 0..self.size[0] {
                let point = self.position(x, y);
                let distance = box_distance(&value.shape, point);
                let body = coverage(distance, pixel);
                let inner = coverage(distance + f64::from(value.border_width), pixel);
                let mut shadow = [0.; 4];
                if let Some(value_shadow) = &value.shadow {
                    let d = box_distance(
                        &value.shape,
                        [
                            point[0] - f64::from(value_shadow.offset[0]),
                            point[1] - f64::from(value_shadow.offset[1]),
                        ],
                    );
                    let sigma = f64::from(value_shadow.blur_radius).max(pixel) / 3.;
                    shadow = light(rgba(value_shadow.rgba))
                        .map(|v| v * (-0.5 * (d.max(0.) / sigma).powi(2)).exp());
                }
                // Gradient palettes are declared in encoded sRGB. Evaluate the
                // source palette first, decode its sample, then blend linearly.
                let ink = light(fill(value, point)).map(|v| v * inner);
                let border = light(rgba(value.border_rgba)).map(|v| v * (body - inner).max(0.));
                let body = std::array::from_fn(|c| ink[c] + border[c]);
                let at = y as usize * self.size[0] as usize + x as usize;
                self.pixels[at] = source_over(source_over(body, shadow), self.pixels[at]);
            }
        }
        Ok(())
    }
    pub fn draw_backdrop_blur(&mut self, value: &BackdropBlur) -> Result<()> {
        value.shape.validate(&[])?;
        ensure!(
            value.blur_radius <= MAX_BLUR_RADIUS,
            "backdrop radius exceeds limit"
        );
        let source = self.pixels.clone();
        let mut horizontal = source.clone();
        let radius = f64::from(value.blur_radius) / self.pixel_width();
        let size = self.size;
        let blur = |pixels: &[[f64; 4]], x: u32, y: u32, axis: usize| {
            let mut sum = [0.; 4];
            let mut total = 0.;
            for tap in -8..=8 {
                let d = f64::from(tap) / 8.;
                let w = (-4.5 * d * d).exp();
                let mut uv = [
                    (f64::from(x) + 0.5) / f64::from(size[0]),
                    (f64::from(y) + 0.5) / f64::from(size[1]),
                ];
                uv[axis] += d * radius / f64::from(size[axis]);
                let c = sample(pixels, size, uv);
                for channel in 0..4 {
                    sum[channel] += c[channel] * w;
                }
                total += w;
            }
            sum.map(|v| v / total)
        };
        for y in 0..size[1] {
            for x in 0..size[0] {
                horizontal[y as usize * size[0] as usize + x as usize] = blur(&source, x, y, 0);
            }
        }
        for y in 0..size[1] {
            for x in 0..size[0] {
                let amount = coverage(
                    box_distance(&value.shape, self.position(x, y)),
                    self.pixel_width(),
                );
                let color = source_over(light(rgba(value.tint)), blur(&horizontal, x, y, 1))
                    .map(|v| v * amount);
                let at = y as usize * size[0] as usize + x as usize;
                self.pixels[at] = source_over(color, source[at]);
            }
        }
        Ok(())
    }
    pub fn draw_window_transform(
        &mut self,
        image: &[u8],
        size: [u32; 2],
        rectangle: SceneRect,
        value: &WindowVisualTransform,
    ) -> Result<()> {
        ensure!(
            size[0] > 0 && size[1] > 0 && size[0] as usize * size[1] as usize * 4 == image.len(),
            "invalid reference image"
        );
        ensure!(
            value.opacity <= 1000 && value.scale.iter().all(|v| (1..=8000).contains(v)),
            "invalid reference transform"
        );
        let source: Vec<_> = image
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| light(read(p)))
            .collect();
        for y in 0..self.size[1] {
            for x in 0..self.size[0] {
                let p = self.position(x, y);
                let local: [f64; 2] = std::array::from_fn(|c| {
                    f64::from(value.pivot[c])
                        + (p[c] - f64::from(value.pivot[c]) - f64::from(value.translation[c]))
                            * 1000.
                            / f64::from(value.scale[c])
                });
                let uv = [
                    (local[0] - f64::from(rectangle.x)) / f64::from(rectangle.width),
                    (local[1] - f64::from(rectangle.y)) / f64::from(rectangle.height),
                ];
                if uv.iter().any(|v| !(0.0..1.).contains(v)) {
                    continue;
                }
                let color = sample(&source, size, uv).map(|v| v * f64::from(value.opacity) / 1000.);
                let at = y as usize * self.size[0] as usize + x as usize;
                self.pixels[at] = source_over(color, self.pixels[at]);
            }
        }
        Ok(())
    }
}

/// Convenience at a reference API boundary. For several operations without an
/// intervening encoded image, retain a LinearCanvas and call write_srgb once.
pub fn draw_shaped_box_linear(canvas: &mut RgbaCanvas<'_>, value: &ShapedBox) -> Result<()> {
    let mut linear = LinearCanvas::from_srgb(canvas)?;
    linear.draw_shaped_box(value)?;
    linear.write_srgb(canvas.pixels)
}
pub fn draw_backdrop_blur_linear(canvas: &mut RgbaCanvas<'_>, value: &BackdropBlur) -> Result<()> {
    let mut linear = LinearCanvas::from_srgb(canvas)?;
    linear.draw_backdrop_blur(value)?;
    linear.write_srgb(canvas.pixels)
}
pub fn draw_window_transform_linear(
    canvas: &mut RgbaCanvas<'_>,
    image: &[u8],
    size: [u32; 2],
    rectangle: SceneRect,
    value: &WindowVisualTransform,
) -> Result<()> {
    let mut linear = LinearCanvas::from_srgb(canvas)?;
    linear.draw_window_transform(image, size, rectangle, value)?;
    linear.write_srgb(canvas.pixels)
}
