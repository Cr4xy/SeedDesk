//! Deterministic straight-RGBA reference drawing for generation tests and galleries.
//! Pixels are sampled at their centers. GPU buffers use the equivalent premultiplied colors.
use super::*;
use anyhow::ensure;

pub struct RgbaCanvas<'a> {
    pub pixels: &'a mut [u8],
    pub size: [u32; 2],
    pub viewport: SceneRect,
    /// Exact output/capture render scale; rounding the buffer's extent never
    /// changes the sampling grid of its final fractional logical pixel.
    pub scale_percent: u32,
}
impl RgbaCanvas<'_> {
    pub fn validate(&self) -> Result<()> {
        let bytes = u64::from(self.size[0]) * u64::from(self.size[1]) * 4;
        ensure!(
            self.size[0] > 0
                && self.size[1] > 0
                && bytes <= 64 * 1024 * 1024
                && bytes == self.pixels.len() as u64,
            "reference canvas has invalid dimensions or byte length"
        );
        ensure!(
            self.viewport.width > 0
                && self.viewport.height > 0
                && (1..=400).contains(&self.scale_percent),
            "reference viewport is empty"
        );
        Ok(())
    }
    fn position(&self, x: u32, y: u32) -> [f64; 2] {
        let pixel = self.pixel_width();
        [
            f64::from(self.viewport.x) + (f64::from(x) + 0.5) * pixel,
            f64::from(self.viewport.y) + (f64::from(y) + 0.5) * pixel,
        ]
    }
    fn pixel_width(&self) -> f64 {
        1024.0 * 100.0 / f64::from(self.scale_percent)
    }
}

/// Signed distance to a box with independently rounded or cut corners.
#[must_use]
pub fn box_distance(shape: &BoxShape, point: [f64; 2]) -> f64 {
    let r = shape.rectangle;
    let p = [
        point[0] - f64::from(r.x) - f64::from(r.width) / 2.0,
        point[1] - f64::from(r.y) - f64::from(r.height) / 2.0,
    ];
    let corner = match (p[0] >= 0.0, p[1] >= 0.0) {
        (false, false) => 0,
        (true, false) => 1,
        (true, true) => 2,
        (false, true) => 3,
    };
    let q = [
        p[0].abs() - f64::from(r.width) / 2.0,
        p[1].abs() - f64::from(r.height) / 2.0,
    ];
    let rect = q[0].max(0.0).hypot(q[1].max(0.0)) + q[0].max(q[1]).min(0.0);
    match shape.corners[corner] {
        BoxCorner::Square => rect,
        BoxCorner::Radius(radius) => {
            let radius = f64::from(radius);
            let q = [q[0] + radius, q[1] + radius];
            q[0].max(0.0).hypot(q[1].max(0.0)) + q[0].max(q[1]).min(0.0) - radius
        }
        BoxCorner::Cut(cut) => rect.max((q[0] + q[1] + f64::from(cut)) / std::f64::consts::SQRT_2),
        BoxCorner::Scoop(scoop) => {
            let reach = (f64::from(r.width) * 0.5).min(f64::from(r.height) * 0.5);
            let s = f64::from(scoop).clamp(0.0, reach);
            if s <= 0.0 {
                rect
            } else if q[0] <= 0.0 && q[1] <= 0.0 {
                rect.max(s - q[0].hypot(q[1]))
            } else if q[0] <= -s || q[1] <= -s {
                rect
            } else {
                (q[0] + s).hypot(q[1]).min(q[0].hypot(q[1] + s))
            }
        }
    }
}
fn coverage(distance: f64, pixel: f64) -> f64 {
    (0.5 - distance / pixel).clamp(0.0, 1.0)
}
fn rgba(color: [u8; 4]) -> [f64; 4] {
    color.map(|v| f64::from(v) / 255.0)
}
fn mix(a: [f64; 4], b: [f64; 4], t: f64) -> [f64; 4] {
    std::array::from_fn(|i| a[i] * (1.0 - t) + b[i] * t)
}
fn premultiply(c: [f64; 4]) -> [f64; 4] {
    [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]]
}
fn unpremultiply(c: [f64; 4]) -> [f64; 4] {
    if c[3] == 0.0 {
        [0.0; 4]
    } else {
        [c[0] / c[3], c[1] / c[3], c[2] / c[3], c[3]]
    }
}
fn over(source: [f64; 4], destination: [f64; 4]) -> [f64; 4] {
    let alpha = source[3] + destination[3] * (1.0 - source[3]);
    if alpha == 0.0 {
        return [0.0; 4];
    }
    [
        (source[0] * source[3] + destination[0] * destination[3] * (1.0 - source[3])) / alpha,
        (source[1] * source[3] + destination[1] * destination[3] * (1.0 - source[3])) / alpha,
        (source[2] * source[3] + destination[2] * destination[3] * (1.0 - source[3])) / alpha,
        alpha,
    ]
}
fn write(destination: &mut [u8], color: [f64; 4]) {
    for (byte, value) in destination.iter_mut().zip(color) {
        *byte = (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    }
}
fn read(pixel: &[u8]) -> [f64; 4] {
    std::array::from_fn(|i| f64::from(pixel[i]) / 255.0)
}
fn fill(value: &ShapedBox, point: [f64; 2]) -> [f64; 4] {
    let r = value.shape.rectangle;
    let uv = [
        (point[0] - f64::from(r.x)) * 1024.0 / f64::from(r.width),
        (point[1] - f64::from(r.y)) * 1024.0 / f64::from(r.height),
    ];
    match value.fill {
        BoxFill::Solid { rgba: color } => rgba(color),
        BoxFill::Linear { start, end, colors } => {
            let delta = [f64::from(end[0] - start[0]), f64::from(end[1] - start[1])];
            let t = ((uv[0] - f64::from(start[0])) * delta[0]
                + (uv[1] - f64::from(start[1])) * delta[1])
                / (delta[0] * delta[0] + delta[1] * delta[1]);
            mix(rgba(colors[0]), rgba(colors[1]), t.clamp(0.0, 1.0))
        }
        BoxFill::Radial {
            center,
            radius,
            colors,
        } => mix(
            rgba(colors[0]),
            rgba(colors[1]),
            ((uv[0] - f64::from(center[0])).hypot(uv[1] - f64::from(center[1]))
                / f64::from(radius))
            .clamp(0.0, 1.0),
        ),
    }
}
/// Draw one box, its interior border and analytical outer shadow/glow.
pub fn draw_shaped_box(canvas: &mut RgbaCanvas<'_>, value: &ShapedBox) -> Result<()> {
    canvas.validate()?;
    value.validate(&[])?;
    let pixel = canvas.pixel_width();
    for y in 0..canvas.size[1] {
        for x in 0..canvas.size[0] {
            let point = canvas.position(x, y);
            let distance = box_distance(&value.shape, point);
            let body = coverage(distance, pixel);
            let inner = coverage(distance + f64::from(value.border_width), pixel);
            let mut color = [0.0; 4];
            if let Some(shadow) = &value.shadow {
                let distance = box_distance(
                    &value.shape,
                    [
                        point[0] - f64::from(shadow.offset[0]),
                        point[1] - f64::from(shadow.offset[1]),
                    ],
                );
                let sigma = f64::from(shadow.blur_radius).max(pixel) / 3.0;
                color = rgba(shadow.rgba);
                color[3] *= (-0.5 * (distance.max(0.0) / sigma).powi(2)).exp();
            }
            let mut ink = fill(value, point);
            ink[3] *= inner;
            let mut border = rgba(value.border_rgba);
            border[3] *= (body - inner).max(0.0);
            // Fill and border partition one silhouette's coverage; their
            // antialiasing seam must not expose the pixels beneath an opaque box.
            let ink = premultiply(ink);
            let border = premultiply(border);
            color = over(
                unpremultiply(std::array::from_fn(|i| ink[i] + border[i])),
                color,
            );
            let index = (y as usize * canvas.size[0] as usize + x as usize) * 4;
            let blended = over(color, read(&canvas.pixels[index..index + 4]));
            write(&mut canvas.pixels[index..index + 4], blended);
        }
    }
    Ok(())
}
/// Bilinear sampling with clamp-to-edge, also used by GPU reference effects.
#[must_use]
pub fn sample_rgba(pixels: &[u8], size: [u32; 2], uv: [f64; 2]) -> [f64; 4] {
    if size.contains(&0) || u64::from(size[0]) * u64::from(size[1]) * 4 != pixels.len() as u64 {
        return [0.0; 4];
    }
    let p = [
        uv[0] * f64::from(size[0]) - 0.5,
        uv[1] * f64::from(size[1]) - 0.5,
    ];
    let texel = |x: f64, y: f64| {
        let x = x.clamp(0.0, f64::from(size[0] - 1)) as usize;
        let y = y.clamp(0.0, f64::from(size[1] - 1)) as usize;
        premultiply(read(&pixels[(y * size[0] as usize + x) * 4..][..4]))
    };
    let a = mix(
        texel(p[0].floor(), p[1].floor()),
        texel(p[0].floor() + 1.0, p[1].floor()),
        p[0].fract().rem_euclid(1.0),
    );
    let b = mix(
        texel(p[0].floor(), p[1].floor() + 1.0),
        texel(p[0].floor() + 1.0, p[1].floor() + 1.0),
        p[0].fract().rem_euclid(1.0),
    );
    unpremultiply(mix(a, b, p[1].fract().rem_euclid(1.0)))
}
/// Draw one 17-tap separable Gaussian backdrop region over the pixels already beneath it.
pub fn draw_backdrop_blur(canvas: &mut RgbaCanvas<'_>, value: &BackdropBlur) -> Result<()> {
    canvas.validate()?;
    value.shape.validate(&[])?;
    ensure!(
        value.blur_radius <= MAX_BLUR_RADIUS,
        "backdrop radius exceeds limit"
    );
    let source = canvas.pixels.to_vec();
    let mut horizontal = source.clone();
    let radius = f64::from(value.blur_radius);
    let pixel_width = canvas.pixel_width();
    let size = canvas.size;
    let blur = |pixels: &[u8], x: u32, y: u32, axis: usize| {
        let mut sum = [0.0; 4];
        let mut weights = 0.0;
        for tap in -8..=8 {
            let d = f64::from(tap) / 8.0;
            let weight = (-4.5 * d * d).exp();
            let mut uv = [
                (f64::from(x) + 0.5) / f64::from(canvas.size[0]),
                (f64::from(y) + 0.5) / f64::from(canvas.size[1]),
            ];
            uv[axis] += d * radius / pixel_width / f64::from(size[axis]);
            let color = premultiply(sample_rgba(pixels, canvas.size, uv));
            for i in 0..4 {
                sum[i] += color[i] * weight;
            }
            weights += weight;
        }
        unpremultiply(sum.map(|value| value / weights))
    };
    for y in 0..canvas.size[1] {
        for x in 0..canvas.size[0] {
            let i = (y as usize * canvas.size[0] as usize + x as usize) * 4;
            write(&mut horizontal[i..i + 4], blur(&source, x, y, 0));
        }
    }
    let pixel = canvas.pixel_width();
    for y in 0..canvas.size[1] {
        for x in 0..canvas.size[0] {
            let amount = coverage(box_distance(&value.shape, canvas.position(x, y)), pixel);
            if amount == 0.0 {
                continue;
            }
            let color = over(rgba(value.tint), blur(&horizontal, x, y, 1));
            let i = (y as usize * canvas.size[0] as usize + x as usize) * 4;
            write(
                &mut canvas.pixels[i..i + 4],
                unpremultiply(mix(
                    premultiply(read(&source[i..i + 4])),
                    premultiply(color),
                    amount,
                )),
            );
        }
    }
    Ok(())
}
pub fn draw_window_transform(
    canvas: &mut RgbaCanvas<'_>,
    image: &[u8],
    size: [u32; 2],
    rectangle: SceneRect,
    value: &WindowVisualTransform,
) -> Result<()> {
    canvas.validate()?;
    ensure!(
        size.iter().all(|v| *v > 0)
            && u64::from(size[0]) * u64::from(size[1]) * 4 == image.len() as u64
            && image.len() <= 64 * 1024 * 1024
            && rectangle.width > 0
            && rectangle.height > 0,
        "invalid window reference image"
    );
    ensure!(
        value.opacity <= 1000 && value.scale.iter().all(|v| (1..=8000).contains(v)),
        "invalid window reference transform"
    );
    for y in 0..canvas.size[1] {
        for x in 0..canvas.size[0] {
            let p = canvas.position(x, y);
            let local: [f64; 2] = std::array::from_fn(|i| {
                f64::from(value.pivot[i])
                    + (p[i] - f64::from(value.pivot[i]) - f64::from(value.translation[i])) * 1000.0
                        / f64::from(value.scale[i])
            });
            let uv = [
                (local[0] - f64::from(rectangle.x)) / f64::from(rectangle.width),
                (local[1] - f64::from(rectangle.y)) / f64::from(rectangle.height),
            ];
            if uv.iter().any(|v| !(0.0..1.0).contains(v)) {
                continue;
            }
            let mut color = sample_rgba(image, size, uv);
            color[3] *= f64::from(value.opacity) / 1000.0;
            let i = (y as usize * canvas.size[0] as usize + x as usize) * 4;
            let blended = over(color, read(&canvas.pixels[i..i + 4]));
            write(&mut canvas.pixels[i..i + 4], blended);
        }
    }
    Ok(())
}
/// The fixed effect inputs. A generation supplies its CPU evaluator alongside GLSL.
/// Arbitrary GLSL is never interpreted by a headless broker.
pub struct EffectUniforms {
    pub time_seconds: f32,
    pub output_size: [f32; 2],
    pub pointer: [f32; 2],
    pub parameters: [f32; EFFECT_PARAMETER_COUNT],
}
pub fn draw_full_screen_effect(
    canvas: &mut RgbaCanvas<'_>,
    uniforms: &EffectUniforms,
    evaluate: impl Fn([f64; 2], [f64; 4], &EffectUniforms) -> [f64; 4],
) -> Result<()> {
    canvas.validate()?;
    for y in 0..canvas.size[1] {
        for x in 0..canvas.size[0] {
            let uv = [
                (f64::from(x) + 0.5) / f64::from(canvas.size[0]),
                (f64::from(y) + 0.5) / f64::from(canvas.size[1]),
            ];
            let i = (y as usize * canvas.size[0] as usize + x as usize) * 4;
            let evaluated = evaluate(uv, read(&canvas.pixels[i..i + 4]), uniforms);
            write(&mut canvas.pixels[i..i + 4], evaluated);
        }
    }
    Ok(())
}

#[path = "reference_linear.rs"]
pub mod linear;
#[path = "reference_particles.rs"]
pub mod particles;
#[allow(unused_imports)] // Shared reference also compiles in source-asset tests.
pub use linear::{
    draw_backdrop_blur_linear, draw_shaped_box_linear, draw_window_transform_linear, LinearCanvas,
};
