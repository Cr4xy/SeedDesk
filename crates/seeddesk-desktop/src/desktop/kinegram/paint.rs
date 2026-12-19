//! Reconstruct vector edges at the aperture, then integrate horizontal
//! spans across four subrows. Coverage is accumulated before blending so
//! that a moving diagonal has one sharp, antialiased silhouette.

use super::*;
use seeddesk_ui::appearance::theme::kinegram::{HEIGHT, WIDTH};

const SAMPLES: usize = 4;

/// Only for this one composition. A sliver still needs the complete
/// silhouette. Charge it in full once, share it across occlusion fragments
/// and windows at the same register, and cap actual reconstructed area.
#[derive(Default)]
pub(super) struct Sheets {
    sheets: Vec<(i32, Arc<RasterImage>)>,
    pixels: usize,
}

impl Sheets {
    #[cfg(test)]
    pub(super) fn count(&self) -> usize {
        self.sheets.len()
    }

    // Reserve all distinct native sizes before doing any drawing.
    // Missing either half of a display seam refuses the whole plate.
    pub(super) fn fits(&self, print: &Kinegram, plate: &Plate) -> bool {
        let mut cost = self.pixels;
        for (i, &piece) in plate.pieces.iter().enumerate() {
            if self.find(print, piece).is_none()
                && !plate.pieces[..i].iter().any(|p| p.size == piece.size)
            {
                cost += piece.size[0] as usize * piece.size[1] as usize;
            }
        }
        cost <= MAX_PIXELS
    }

    fn find(&self, print: &Kinegram, piece: Piece) -> Option<&Arc<RasterImage>> {
        let phase = register(print, piece);
        let [width, height] = piece.size.map(|v| v as u32);
        self.sheets
            .iter()
            .find(|(x, image)| *x == phase && image.width == width && image.height == height)
            .map(|(_, image)| image)
    }

    pub(super) fn sample(&mut self, print: &Kinegram, piece: Piece) -> Arc<RasterImage> {
        let full = if let Some(image) = self.find(print, piece) {
            image
        } else {
            let phase = register(print, piece);
            self.pixels += piece.size[0] as usize * piece.size[1] as usize;
            debug_assert!(self.pixels <= MAX_PIXELS);
            self.sheets.push((phase, draw(print, phase, piece.size)));
            &self.sheets.last().unwrap().1
        };
        if piece.extent == piece.size {
            return Arc::clone(full);
        }
        let [x, y] = piece.offset.map(|v| v as usize);
        let [w, h] = piece.extent.map(|v| v as usize);
        let mut slice = Vec::with_capacity(w * h * 4);
        for row in y..y + h {
            let start = (row * full.width as usize + x) * 4;
            slice.extend_from_slice(&full.pixels[start..start + w * 4]);
        }
        image(piece.extent, slice)
    }
}

fn register(print: &Kinegram, piece: Piece) -> i32 {
    piece
        .registration
        .rem_euclid(i32::from(print.pitch) * i32::from(print.poses))
}

pub(super) fn draw(print: &Kinegram, registration: i32, size: [i32; 2]) -> Arc<RasterImage> {
    let [width, height] = size.map(|v| v as usize);
    let mut pixels = print.colours[0].premultiplied().repeat(width * height);
    let mut polygon = Vec::new();
    let mut crossings = Vec::new();
    let mut coverage = vec![0.0f32; width];
    let scale = [
        size[0] as f32 / f32::from(WIDTH),
        size[1] as f32 / f32::from(HEIGHT),
    ];
    for layer in &print.layers {
        let ink = print.colours[usize::from(layer.ink)].premultiplied();
        polygon.clear();
        let mut start = height;
        let mut end = 0;
        for [x, y] in layer.read(registration, print.pitch) {
            let x = x * scale[0];
            let y = y * scale[1];
            start = start.min(y as usize);
            end = end.max(y.ceil() as usize);
            polygon.push([x, y]);
        }
        polygon.push(polygon[0]);
        for row in start..end.min(height) {
            let mut first = width;
            let mut last = 0;
            for sample in 0..SAMPLES {
                let y = row as f32 + (sample as f32 + 0.5) / SAMPLES as f32;
                crossings.clear();
                for edge in polygon.windows(2) {
                    let [x0, y0] = edge[0];
                    let [x1, y1] = edge[1];
                    if (y0 > y) != (y1 > y) {
                        crossings
                            .push((x0 + (y - y0) * (x1 - x0) / (y1 - y0)).clamp(0., width as f32));
                    }
                }
                crossings.sort_unstable_by(f32::total_cmp);
                for &[left, right] in crossings.as_chunks::<2>().0 {
                    let a = left as usize;
                    let b = right.ceil() as usize;
                    first = first.min(a);
                    last = last.max(b);
                    for (index, value) in coverage[a..b].iter_mut().enumerate() {
                        let x = (a + index) as f32;
                        *value += right.min(x + 1.) - left.max(x);
                    }
                }
            }
            for (x, value) in coverage.iter_mut().enumerate().take(last).skip(first) {
                let alpha = std::mem::take(value) / SAMPLES as f32;
                let at = (row * width + x) * 4;
                for (channel, &colour) in pixels[at..at + 3].iter_mut().zip(&ink) {
                    let old = f32::from(*channel);
                    *channel = (old + alpha * (f32::from(colour) - old) + 0.5) as u8;
                }
            }
        }
    }
    image(size, pixels)
}

fn image(size: [i32; 2], pixels: Vec<u8>) -> Arc<RasterImage> {
    let [width, height] = size.map(|v| v as u32);
    Arc::new(RasterImage {
        id: raster_image_identity(width, height, &pixels),
        width,
        height,
        pixels: pixels.into(),
    })
}
