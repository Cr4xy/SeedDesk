//! Engraved native-resolution nautical instruments (compass rose, graticule
//! registers, and top scale comb). The bathymetry, contours, and coastline
//! shade natively per display pixel via `NodeKind::ContourChart`.
use super::*;

type Ink = [u8; 4];

fn mix(a: Ink, b: Ink, amount: f32) -> Ink {
    let t = amount.clamp(0., 1.);
    let mut c = [255; 4];
    for i in 0..3 {
        c[i] = (a[i] as f32 + t * (b[i] as f32 - a[i] as f32) + 0.5) as u8;
    }
    c
}

fn faded(mut ink: Ink, alpha: f32) -> Ink {
    for c in &mut ink {
        *c = (*c as f32 * alpha.clamp(0., 1.) + 0.5) as u8;
    }
    ink
}

fn image(w: usize, h: usize, pixels: Vec<u8>) -> Arc<RasterImage> {
    let (width, height) = (w as u32, h as u32);
    Arc::new(RasterImage {
        id: raster_image_identity(width, height, &pixels),
        width,
        height,
        pixels: pixels.into(),
    })
}

fn native(grid: OutputGrid, x: usize, y: usize, image: Arc<RasterImage>) -> RasterSceneElement {
    let mut rectangle =
        grid.device_rect(x as i32, y as i32, image.width as i32, image.height as i32);
    let bounds = SceneRect::from_logical(grid.output);
    // An edge rounded up to the last pixel can extend a fraction beyond
    // the logical display. Retain that pixel and clip its scene extent.
    rectangle.width = rectangle.width.min(bounds.x + bounds.width - rectangle.x);
    rectangle.height = rectangle.height.min(bounds.y + bounds.height - rectangle.y);
    RasterSceneElement {
        solid_elements_before: 0,
        rectangle,
        image,
        pointer_opaque: false,
    }
}

// The plate is made once per grid. Subdivide the rose into sixteen
// compass points, each with a light and dark facet. The wider cardinal
// points cross a pair of graduated brass rings.
fn rose(side: usize, brass: Ink, ivory: Ink, navy: Ink) -> Arc<RasterImage> {
    use std::f32::consts::PI;
    let radius = side as f32 * 0.5;
    let scale = radius / 72.;
    // All four quadrants repeat by rotation, including the split facets.
    let mut pixels = vec![0; 4 * side * side];
    for j in 0..side / 2 {
        for i in 0..side / 2 {
            let x = (i as f32 + 0.5 - radius) / scale;
            let y = (j as f32 + 0.5 - radius) / scale;
            let r = (x * x + y * y).sqrt();
            // Even the longest taper reaches zero coverage before
            // radius 67 + 67/9, including its soft tip.
            if r > 75. {
                continue;
            }
            let angle = x.atan2(-y) * 8. / PI;
            let ray = angle.round();
            let (sin, cos) = ((angle - ray) * PI / 8.).sin_cos();
            let spoke = ray as i32;
            let (reach, base) = if spoke % 4 == 0 {
                (67., 9.)
            } else if spoke % 2 == 0 {
                (51., 6.)
            } else {
                (35., 4.)
            };
            let edge = (reach - r * cos) * base / reach - (r * sin).abs();
            let ring = |radius: f32, weight: f32| (weight - (r - radius).abs()) * scale + 0.5;
            let ticks = angle * 8.;
            let weight = if ticks.round() as i32 % 4 == 0 {
                4.
            } else {
                2.
            };
            let tick = (0.5 - (ticks - ticks.round()).abs() * 2.6).min(weight - (r - 52.).abs())
                * scale
                + 0.5;
            let rule = ring(48., 0.7)
                .max(ring(56., 0.55))
                .max(ring(42., 0.34))
                .max(tick);
            let face = if sin > 0. {
                navy
            } else if spoke % 4 == 0 {
                ivory
            } else {
                brass
            };
            let mut ink = faded(brass, rule);
            if edge > -1. {
                ink = faded(mix(brass, face, edge * scale), 1. + edge * scale);
            }
            if r < 6. {
                ink = mix(navy, ivory, ring(5., 0.7).max(ring(0., 2.)));
            }
            for (u, v) in [
                (i, j),
                (side - 1 - j, i),
                (side - 1 - i, side - 1 - j),
                (j, side - 1 - i),
            ] {
                let at = 4 * (v * side + u);
                pixels[at..at + 4].copy_from_slice(&ink);
            }
        }
    }
    image(side, side, pixels)
}

pub(super) fn instruments(grid: OutputGrid, spec: &Contours) -> Vec<RasterSceneElement> {
    let w = grid.device_offset(grid.output.width) as usize;
    let h = grid.device_offset(grid.output.height) as usize;
    let short = w.min(h);
    let side = (short / 5).clamp(60, 216) & !1;
    let brass = spec
        .bands
        .iter()
        .find(|b| b.level == 0)
        .unwrap()
        .fill
        .to_rgba();
    let ivory = mix(brass, [255; 4], 0.56);
    let navy = spec.deep.to_rgba();
    let margin = (short / 24).max(12);
    let mut result = vec![native(
        grid,
        w - side - margin,
        margin,
        rose(side, brass, ivory, navy),
    )];
    // Repeat one tiny register on a square graticule and a heavier
    // comb on the top margin. The middle long tick splits each unit.
    let step = (short / 5).max(w.max(h) / 12);
    let mut crosses = vec![0u8; 4 * 13 * 13];
    for i in 0..13 {
        for idx in [i * 13 + 6, 6 * 13 + i] {
            crosses[idx * 4..][..4]
                .copy_from_slice(&faded(spec.ink.to_rgba(), if i == 6 { 0. } else { 0.43 }));
        }
    }
    let cross = image(13, 13, crosses);
    for y in (step / 2..h - 6).step_by(step) {
        for x in (step / 2..w - 6).step_by(step) {
            if x + margin + side < w || y > margin + side {
                result.push(native(grid, x - 6, y - 6, Arc::clone(&cross)));
            }
        }
    }
    let mut comb = vec![0; 4 * step * 9];
    for i in 0..step {
        let tick = (i + 1) * 10 / step;
        let length = if i * 10 / step != (i + 1) * 10 / step {
            if tick.is_multiple_of(5) {
                9
            } else {
                4
            }
        } else {
            1
        };
        for j in 0..length {
            let at = 4 * (j * step + i);
            comb[at..at + 4].copy_from_slice(&faded(brass, if j == 0 { 0.43 } else { 0.7 }));
        }
    }
    let rule = image(step, 9, comb);
    let n = (w - margin * 2) / step;
    for k in 0..n {
        result.push(native(
            grid,
            (w - step * n) / 2 + k * step,
            margin / 2,
            Arc::clone(&rule),
        ));
    }
    result
}
