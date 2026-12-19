//! Direct half-pixel line sampling, without a source-sized polygon mask or a
//! line-sized bounding-box image. Only the final normalized line is allocated.

use rten_imageproc::{bounding_rect, PointF, RotatedRect};
use rten_tensor::NdTensor;

use super::PixelSource;

pub(super) const MAX_LINE_WIDTH: u32 = 2400;
const BLACK: f32 = -0.5;

/// Match OCRS's byte-to-grey conversion, including accumulation order.
fn grey(rgb: [u8; 3]) -> f32 {
    let mut value = BLACK;
    for (byte, weight) in rgb
        .into_iter()
        .zip([0.299 / 255., 0.587 / 255., 0.114 / 255.])
    {
        value += byte as f32 * weight;
    }
    value
}

fn lerp(a: f32, b: f32, weight: f32) -> f32 {
    (1. - weight) * a + weight * b
}

/// Truncate vertices toward zero (including off-page) to match OCRS's integer polygon.
struct LinePolygon {
    vertices: Vec<[i64; 2]>,
    top: i64,
    left: i64,
    width: i64,
    height: i64,
}

impl LinePolygon {
    fn new(words: &[RotatedRect]) -> Result<Self, String> {
        let mut edges = Vec::with_capacity(words.len());
        for word in words {
            let mut corners = word.corners();
            corners.sort_by(|a, b| a.x.total_cmp(&b.x));
            let mut left = [corners[0], corners[1]];
            let mut right = [corners[2], corners[3]];
            left.sort_by(|a, b| a.y.total_cmp(&b.y));
            right.sort_by(|a, b| a.y.total_cmp(&b.y));
            edges.push((left, right));
        }
        let point = |p: PointF| [p.y as i64, p.x as i64];
        let mut vertices = Vec::with_capacity(words.len() * 4);
        for (left, right) in &edges {
            vertices.extend([point(left[0]), point(right[0])]);
        }
        for (left, right) in edges.iter().rev() {
            vertices.extend([point(right[1]), point(left[1])]);
        }
        let top = vertices
            .iter()
            .map(|p| p[0])
            .min()
            .ok_or("the detected line has no words")?;
        let left = vertices.iter().map(|p| p[1]).min().unwrap();
        let height = vertices.iter().map(|p| p[0]).max().unwrap() - top;
        let width = vertices.iter().map(|p| p[1]).max().unwrap() - left;
        if height <= 0 || width <= 0 {
            return Err("the detected line has no readable area".to_owned());
        }
        Ok(Self {
            vertices,
            top,
            left,
            width,
            height,
        })
    }

    /// Match RTen FillIter's rounded-up downward-edge scanline rule; i128 avoids i32 overflow on
    /// u32 coordinates.
    fn contains(&self, y: i64, x: i64) -> bool {
        let mut crossings = 0;
        for (a, b) in self
            .vertices
            .iter()
            .zip(self.vertices.iter().cycle().skip(1))
        {
            let (a, b) = if a[0] <= b[0] { (a, b) } else { (b, a) };
            if y < a[0] || y >= b[0] {
                continue;
            }
            let dy = i128::from(b[0] - a[0]);
            let dx = i128::from(b[1] - a[1]);
            if i128::from(x - a[1]) * dy >= dx * i128::from(y - a[0]) {
                crossings += 1;
            }
        }
        crossings % 2 == 1
    }

    fn pixel(&self, source: &mut impl PixelSource, y: i64, x: i64) -> Result<f32, String> {
        let source_y = y + self.top;
        let source_x = x + self.left;
        // OCRS checks both the source point and its bbox-relative destination
        // against the page index rect before copying it into the line image.
        // Preserve that rule at every neighbor, before interpolation.
        if source_x < 0
            || source_y < 0
            || source_x >= i64::from(source.width())
            || source_y >= i64::from(source.height())
            || x >= i64::from(source.width())
            || y >= i64::from(source.height())
            || !self.contains(source_y, source_x)
        {
            return Ok(BLACK);
        }
        source.rgb_pixel(source_x as u32, source_y as u32).map(grey)
    }
}

fn axis(index: u32, input: i64, output: u32) -> (i64, i64, f32) {
    let scale = input as f32 / output as f32;
    // Clamp in the virtual bbox, then mask all four page/polygon neighbors.
    let position = (scale * (index as f32 + 0.5) - 0.5).clamp(0., input as f32 - 1.);
    let first = (position as i64).min(input - 1);
    (first, (first + 1).min(input - 1), position - first as f32)
}

fn resized_width(width: u32, height: u32) -> u32 {
    (height as f32 * (width as f32 / height as f32)).clamp(10., MAX_LINE_WIDTH as f32) as u32
}

/// Pick fixed-point width under float round-trip so OCRS's recognizer resize becomes an identity
/// pass.
fn stable_width(mut width: u32, height: u32) -> u32 {
    loop {
        let next = resized_width(width, height);
        if next == width {
            return width;
        }
        width = next;
    }
}

/// Unit-range floats for OCRS's public ImageSource. Adding its -0.5 bias
/// restores the normalized samples without a byte quantization step.
pub(super) fn line(
    source: &mut impl PixelSource,
    words: &[RotatedRect],
    height: u32,
) -> Result<NdTensor<f32, 3>, String> {
    let bounds = bounding_rect(words.iter()).ok_or("the detected line has no words")?;
    // Match OCRS: aspect uses ceil-trunc integral word bounds, differing from integer polygon bbox
    // at fractional coords.
    let aspect = (bounds.right().ceil() - bounds.left().trunc())
        / (bounds.bottom().ceil() - bounds.top().trunc());
    let proposed_width = (height as f32 * aspect).clamp(10., MAX_LINE_WIDTH as f32) as u32;
    let width = stable_width(proposed_width, height);
    let polygon = LinePolygon::new(words)?;
    let mut data = Vec::with_capacity(height as usize * width as usize);
    for y in 0..height {
        let (y1, y2, wy) = axis(y, polygon.height, height);
        for x in 0..width {
            let (x1, x2, wx) = axis(x, polygon.width, width);
            let tl = polygon.pixel(source, y1, x1)?;
            let tr = polygon.pixel(source, y1, x2)?;
            let bl = polygon.pixel(source, y2, x1)?;
            let br = polygon.pixel(source, y2, x2)?;
            data.push(lerp(lerp(tl, tr, wx), lerp(bl, br, wx), wy) + 0.5);
        }
    }
    Ok(NdTensor::from_data(
        [1, height as usize, width as usize],
        data,
    ))
}

/// One model-sized global overview. Probability masks are created only at
/// this bounded extent, never with the source's virtual dimensions.
pub(super) fn overview(
    source: &mut impl PixelSource,
    width: u32,
    height: u32,
) -> Result<NdTensor<f32, 3>, String> {
    let mut data = Vec::with_capacity(width as usize * height as usize);
    for y in 0..height {
        let (y1, y2, wy) = axis(y, i64::from(source.height()), height);
        for x in 0..width {
            let (x1, x2, wx) = axis(x, i64::from(source.width()), width);
            let tl = grey(source.rgb_pixel(x1 as u32, y1 as u32)?);
            let tr = grey(source.rgb_pixel(x2 as u32, y1 as u32)?);
            let bl = grey(source.rgb_pixel(x1 as u32, y2 as u32)?);
            let br = grey(source.rgb_pixel(x2 as u32, y2 as u32)?);
            data.push(lerp(lerp(tl, tr, wx), lerp(bl, br, wx), wy) + 0.5);
        }
    }
    Ok(NdTensor::from_data(
        [1, height as usize, width as usize],
        data,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rten::FloatOperators;
    use rten_imageproc::{Point, Polygon, RectF, Vec2};
    use rten_tensor::prelude::*;

    struct Generated {
        width: u32,
        height: u32,
        reads: usize,
    }
    impl PixelSource for Generated {
        fn width(&self) -> u32 {
            self.width
        }
        fn height(&self) -> u32 {
            self.height
        }
        fn rgb_pixel(&mut self, x: u32, y: u32) -> Result<[u8; 3], String> {
            assert!(x < self.width && y < self.height);
            self.reads += 1;
            Ok([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8])
        }
    }

    #[test]
    fn direct_polygon_membership_matches_the_scanline_mask_including_edges() {
        let words = [
            RotatedRect::new(
                PointF::from_yx(15.5, 18.2),
                Vec2::from_yx(1., 0.3),
                22.,
                13.,
            ),
            RotatedRect::new(
                PointF::from_yx(19., 45.5),
                Vec2::from_yx(1., -0.2),
                20.,
                19.,
            ),
        ];
        let region = LinePolygon::new(&words).unwrap();
        let polygon = Polygon::new(
            region
                .vertices
                .iter()
                .map(|p| Point::from_yx(p[0] as i32, p[1] as i32))
                .collect::<Vec<_>>(),
        );
        let filled = polygon
            .fill_iter()
            .map(|p| (p.y, p.x))
            .collect::<std::collections::BTreeSet<_>>();
        for y in 0..40 {
            for x in 0..70 {
                assert_eq!(
                    region.contains(y, x),
                    filled.contains(&(y as i32, x as i32)),
                    "at {x},{y}"
                );
            }
        }
    }

    #[test]
    fn a_line_spanning_billions_of_source_pixels_allocates_only_its_normalized_input() {
        let mut source = Generated {
            width: u32::MAX,
            height: 200,
            reads: 0,
        };
        let words = [RotatedRect::from_rect(RectF::from_tlhw(
            30.,
            0.,
            60.,
            u32::MAX as f32,
        ))];
        let tensor = line(&mut source, &words, 50).unwrap();
        assert_eq!(tensor.shape(), [1, 50, MAX_LINE_WIDTH as usize]);
        assert!(source.reads <= 4 * 50 * MAX_LINE_WIDTH as usize);
    }

    #[test]
    fn normalized_sampling_matches_dense_ocrs_mask_resize_at_the_final_width() {
        let reader = super::super::Reader::new().unwrap();
        let mut source = Generated {
            width: 160,
            height: 110,
            reads: 0,
        };
        let mut rgb = Vec::new();
        for y in 0..source.height {
            for x in 0..source.width {
                rgb.extend_from_slice(&source.rgb_pixel(x, y).unwrap());
            }
        }
        let input = reader
            .engine
            .prepare_input(
                ocrs::ImageSource::from_bytes(&rgb, (source.width, source.height)).unwrap(),
            )
            .unwrap();
        let cases = vec![
            vec![RotatedRect::from_rect(RectF::from_tlhw(
                10., 15., 30., 100.,
            ))],
            vec![RotatedRect::from_rect(RectF::from_tlhw(
                -9.2, -13.8, 59.4, 194.7,
            ))],
            vec![
                RotatedRect::new(
                    PointF::from_yx(20.5, 18.2),
                    Vec2::from_yx(1., 0.3),
                    42.,
                    23.,
                ),
                RotatedRect::new(
                    PointF::from_yx(29., 75.5),
                    Vec2::from_yx(1., -0.2),
                    50.,
                    39.,
                ),
            ],
        ];
        for words in cases {
            let sampled = line(&mut source, &words, reader.recognition_height).unwrap();
            let ordinary = reader
                .engine
                .prepare_recognition_input(&input, &words)
                .unwrap();
            assert_eq!(
                sampled.size(2),
                stable_width(ordinary.size(1) as u32, reader.recognition_height) as usize
            );
            // Reference the existing integer polygon fill and RTen resize on
            // these small fixtures. Production never allocates this bbox.
            let region = LinePolygon::new(&words).unwrap();
            let polygon = Polygon::new(
                region
                    .vertices
                    .iter()
                    .map(|p| Point::from_yx(p[0] as i32, p[1] as i32))
                    .collect::<Vec<_>>(),
            );
            let mut dense =
                NdTensor::full([1, 1, region.height as usize, region.width as usize], BLACK);
            for p in polygon.fill_iter() {
                let y = i64::from(p.y) - region.top;
                let x = i64::from(p.x) - region.left;
                if p.y >= 0
                    && p.x >= 0
                    && p.y < source.height as i32
                    && p.x < source.width as i32
                    && y < i64::from(source.height)
                    && x < i64::from(source.width)
                {
                    dense[[0, 0, y as usize, x as usize]] =
                        grey(source.rgb_pixel(p.x as u32, p.y as u32).unwrap());
                }
            }
            let expected = dense
                .resize_image([sampled.size(1), sampled.size(2)])
                .unwrap();
            for (index, (actual, expected)) in sampled.iter().zip(expected.iter()).enumerate() {
                assert!(
                    (actual - 0.5 - expected).abs() <= 1e-7,
                    "sample {index}: {} vs {expected}",
                    actual - 0.5
                );
            }
        }
    }

    #[test]
    fn every_normalized_width_is_stable_before_the_public_recognizer_samples_it() {
        let reader = super::super::Reader::new().unwrap();
        let height = reader.recognition_height;
        let mut maximum_deviation = 0;
        for proposed in 10..=MAX_LINE_WIDTH {
            let final_width = stable_width(proposed, height);
            assert!((10..=proposed).contains(&final_width));
            assert_eq!(resized_width(final_width, height), final_width);
            maximum_deviation = maximum_deviation.max(proposed - final_width);
        }
        eprintln!("recognition height {height}; maximum fixed-point width reduction {maximum_deviation} pixels over widths 10..=2400");
        let mut source = Generated {
            width: 300,
            height: 150,
            reads: 0,
        };
        let words = [RotatedRect::from_rect(RectF::from_tlhw(0., 0., 100., 213.))];
        let sampled = line(&mut source, &words, height).unwrap();
        if height == 50 {
            assert_eq!(sampled.size(2), stable_width(106, height) as usize);
        }
        let prepared = reader
            .engine
            .prepare_input(
                ocrs::ImageSource::from_tensor(sampled.view(), ocrs::DimOrder::Chw).unwrap(),
            )
            .unwrap();
        let whole = [RotatedRect::from_rect(RectF::from_hw(
            height as f32,
            sampled.size(2) as f32,
        ))];
        let roundtrip = reader
            .engine
            .prepare_recognition_input(&prepared, &whole)
            .unwrap();
        assert_eq!(roundtrip.shape(), [sampled.size(1), sampled.size(2)]);
        for (actual, unit) in roundtrip.iter().zip(sampled.iter()) {
            assert_eq!(*actual, unit - 0.5);
        }
    }
}
