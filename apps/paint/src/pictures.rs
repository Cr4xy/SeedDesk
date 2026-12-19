//! Paint renders pictures row-by-row via [`Canvas::device_row`] and [`laid_over_covered`] for
//! edge-rounding parity while handling millions of pixels/frame.
//! Magnified images use nearest-neighbour over a transparency checkerboard; downscaled images
//! average pixels.

use seeddesk_app_drawing::canvas::laid_over_covered;

use crate::canvas::Canvas;
use crate::geom::Rect;
use crate::image::Image;

/// The side of one square of the pattern shown through a transparent picture,
/// in logical pixels.
const CHECK: i32 = 8;
#[allow(dead_code)] // Compiled Original fallback.
const CHECK_LIGHT: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .app_paint_pictures_check_light
    .argb();
#[allow(dead_code)] // Compiled Original fallback.
const CHECK_DARK: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .app_paint_pictures_check_dark
    .argb();

pub trait Pictures {
    /// Draw `image` at logical `origin` and `zoom` clipped to `clip`, showing a checkerboard behind
    /// transparency so it is distinguishable from white.
    /// Uses nearest-neighbour at >=1x (to keep magnified pixels sharp) and pixel averaging at <1x
    /// (to prevent photo aliasing).
    fn draw_image(&mut self, image: &Image, origin: (f64, f64), zoom: f64, clip: Rect);

    /// Overlay `image` directly over existing canvas content without the transparency checkerboard.
    /// Used for floating pasted selections so transparent regions show the underlying picture
    /// rather than "empty".
    fn overlay_image(&mut self, image: &Image, origin: (f64, f64), zoom: f64, clip: Rect);
}

impl Pictures for Canvas<'_> {
    fn draw_image(&mut self, image: &Image, origin: (f64, f64), zoom: f64, clip: Rect) {
        show(self, image, origin, zoom, clip, true);
    }

    fn overlay_image(&mut self, image: &Image, origin: (f64, f64), zoom: f64, clip: Rect) {
        show(self, image, origin, zoom, clip, false);
    }
}

fn show(
    canvas: &mut Canvas,
    image: &Image,
    origin: (f64, f64),
    zoom: f64,
    clip: Rect,
    pattern: bool,
) {
    let zoom = zoom.max(f64::MIN_POSITIVE);
    let (width, height) = canvas.size();
    let area = canvas.device(clip.intersect(Rect::new(0, 0, width, height)));
    let scale = f64::from(canvas.scale());
    let samples = if zoom >= 1.0 {
        1
    } else {
        (1.0 / zoom).round().clamp(1.0, 3.0) as i32
    };
    let step = 1.0 / (f64::from(samples) * scale * zoom);
    // Two divisions per pixel dominate multi-million-pixel frame cost; [`Dividing`] replaces
    // power-of-two divisions with exact reciprocal multiplies
    // (which covers resting output scales 1 or 2 and 100% zoom with bit-identical arithmetic).
    let by_scale = Dividing::by(scale);
    let by_zoom = Dividing::by(zoom);
    let source = |along: f64, from: f64| by_zoom.applied(by_scale.applied(along) - from);
    // Hoist row slice bounds calculation once per row instead of recomputing per pixel across
    // millions of pixels.
    let (first, last) = (area.x.max(0), area.right().min(width * canvas.scale()));
    if first >= last {
        return;
    }
    let square = CHECK * canvas.scale();
    if samples <= 1 {
        // Precompute each window column's source column index and checkerboard parity once before
        // the row loop,
        // eliminating repeated divisions, bounds checks, and rounding across hundreds of rows.
        let columns: Vec<(usize, bool)> = (first..last)
            .map(|x| {
                (
                    picture_column(source(f64::from(x) + 0.5, origin.0), image.width()),
                    odd_square(x, square),
                )
            })
            .collect();
        for y in area.y..area.bottom() {
            let top = source(f64::from(y) + 0.5, origin.1);
            let Some(source_row) = picture_row(top, image.height()) else {
                continue;
            };
            let Some(picture) = image.row(source_row) else {
                continue;
            };
            let odd_row = odd_square(y, square);
            let Some((start, row)) = canvas.device_row(y, first, last) else {
                continue;
            };
            let columns = &columns[usize::try_from(start - first).unwrap_or(0)..];
            for (place, (column, odd)) in row.chunks_exact_mut(4).zip(columns) {
                let Some(colour) = picture.get(*column) else {
                    continue;
                };
                lay_picture_pixel(place, *colour, *odd == odd_row, pattern);
            }
        }
        return;
    }
    let columns: Vec<(f64, bool)> = (first..last)
        .map(|x| (source(f64::from(x) + 0.5, origin.0), odd_square(x, square)))
        .collect();
    for y in area.y..area.bottom() {
        let top = source(f64::from(y) + 0.5, origin.1);
        let odd_row = odd_square(y, square);
        let Some((start, row)) = canvas.device_row(y, first, last) else {
            continue;
        };
        let columns = &columns[usize::try_from(start - first).unwrap_or(0)..];
        for (place, (left, odd)) in row.chunks_exact_mut(4).zip(columns) {
            let Some(colour) = average(image, (*left, top), step, samples) else {
                continue;
            };
            lay_picture_pixel(place, colour, *odd == odd_row, pattern);
        }
    }
}

fn odd_square(along: i32, square: i32) -> bool {
    (along / square) % 2 != 0
}

/// Returns usize::MAX when out of bounds to avoid an Option branch in the inner pixel loop.
fn picture_column(along: f64, width: i32) -> usize {
    if along < 0.0 || along >= f64::from(width) {
        return usize::MAX;
    }
    along as usize
}

fn picture_row(down: f64, height: i32) -> Option<i32> {
    if down < 0.0 || down >= f64::from(height) {
        return None;
    }
    Some(down as i32)
}

fn lay_picture_pixel(place: &mut [u8], colour: u32, light: bool, pattern: bool) {
    let opacity = colour >> 24;
    if opacity == 0xff {
        place.copy_from_slice(&(0xff00_0000 | (colour & 0x00ff_ffff)).to_le_bytes()); // theme-ratchet: content
        return;
    }
    if pattern {
        let checker = if light {
            role_check_light()
        } else {
            role_check_dark()
        };
        place.copy_from_slice(&checker.to_le_bytes());
    }
    laid_over_covered(place, 0xff00_0000 | (colour & 0x00ff_ffff), opacity as u8);
    // theme-ratchet: content
}

#[derive(Clone, Copy)]
enum Dividing {
    By(f64),
    /// Exact power-of-two reciprocal, avoiding costly f64 division per pixel.
    Times(f64),
}

impl Dividing {
    fn by(value: f64) -> Self {
        // Only exact powers of two have exact reciprocals; approximate ones cause 1-pixel seams.
        const MANTISSA: u64 = (1 << (f64::MANTISSA_DIGITS - 1)) - 1;
        if value.is_normal() && value > 0.0 && value.to_bits() & MANTISSA == 0 {
            let reciprocal = 1.0 / value;
            if reciprocal.is_normal() {
                return Self::Times(reciprocal);
            }
        }
        Self::By(value)
    }

    fn applied(self, value: f64) -> f64 {
        match self {
            Self::By(divisor) => value / divisor,
            Self::Times(reciprocal) => value * reciprocal,
        }
    }
}

fn average(image: &Image, point: (f64, f64), step: f64, samples: i32) -> Option<u32> {
    // Check float bounds before truncation to avoid libm floor calls and negative-to-zero
    // truncation.
    if point.0 < 0.0
        || point.1 < 0.0
        || point.0 >= f64::from(image.width())
        || point.1 >= f64::from(image.height())
    {
        return None;
    }
    if samples <= 1 {
        return Some(image.pixel(point.0 as i32, point.1 as i32));
    }
    // Several picture pixels stand behind this one output pixel, so the
    // answer is what they average to, mixed premultiplied so a transparent
    // neighbour lightens rather than darkens.
    let mut sums = [0.0f64; 4];
    let mut counted = 0.0;
    for row in 0..samples {
        for column in 0..samples {
            let x = point.0 + (f64::from(column) - f64::from(samples - 1) / 2.0) * step;
            let y = point.1 + (f64::from(row) - f64::from(samples - 1) / 2.0) * step;
            // Clamp edge samples inside the image to prevent border fade and avoid negative
            // truncation issues.
            let colour = image.pixel(
                (x as i32).clamp(0, image.width() - 1),
                (y as i32).clamp(0, image.height() - 1),
            );
            let alpha = f64::from(colour >> 24) / 255.0;
            sums[0] += f64::from((colour >> 16) & 0xff) * alpha;
            sums[1] += f64::from((colour >> 8) & 0xff) * alpha;
            sums[2] += f64::from(colour & 0xff) * alpha;
            sums[3] += f64::from(colour >> 24);
            counted += 1.0;
        }
    }
    let alpha = sums[3] / counted;
    if alpha <= 0.0 {
        return Some(0);
    }
    let channel = |sum: f64| (sum / counted * 255.0 / alpha).round().clamp(0.0, 255.0) as u32;
    Some(
        (alpha.round().clamp(0.0, 255.0) as u32) << 24
            | channel(sums[0]) << 16
            | channel(sums[1]) << 8
            | channel(sums[2]),
    )
}

fn role_check_light() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| {
        t.palette.widgets.app_paint_pictures_check_light.argb()
    })
}
fn role_check_dark() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.app_paint_pictures_check_dark.argb())
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::{Paint, TRANSPARENT, WHITE};

    const BLACK: u32 = 0xff00_0000; // theme-ratchet: content
    const RED: u32 = 0xffff_0000;

    fn canvas_bytes(width: i32, height: i32, scale: i32) -> Vec<u8> {
        vec![0; (width * height * scale * scale * 4) as usize]
    }

    #[test]
    fn multiplying_stands_in_for_dividing_only_where_it_is_the_same_arithmetic() {
        for divisor in [1.0, 2.0, 4.0, 8.0, 0.5, 0.25, 0.125, 1024.0] {
            let Dividing::Times(reciprocal) = Dividing::by(divisor) else {
                panic!("{divisor} is a power of two");
            };
            for step in 0..20_000 {
                let along = f64::from(step) * 0.5 + 0.5;
                assert_eq!(
                    along * reciprocal,
                    along / divisor,
                    "{along} over {divisor}"
                );
                assert_eq!(-along * reciprocal, -along / divisor);
            }
        }
        for divisor in [
            3.0,
            1.5,
            0.75,
            1.0 / 3.0,
            100.0,
            0.0,
            -2.0,
            f64::NAN,
            f64::INFINITY,
            // Power of two whose reciprocal is subnormal and loses mantissa precision.
            f64::from_bits(2046_u64 << 52),
        ] {
            assert!(
                matches!(Dividing::by(divisor), Dividing::By(_)),
                "{divisor} does not stand in for a division"
            );
        }
    }

    #[test]
    fn a_picture_lands_where_dividing_says_it_does_at_every_scale_and_zoom() {
        // A picture whose every pixel is different, so a source column read
        // one over shows up as a different colour rather than as nothing.
        let mut image = Image::new(23, 17, TRANSPARENT).expect("a picture");
        for y in 0..17 {
            for x in 0..23 {
                image.set(x, y, 0xff00_0000 | ((x as u32) << 8) | ((y as u32) * 7));
                // theme-ratchet: content
            }
        }
        for scale in [1, 2, 3] {
            for zoom in [1.0, 2.0, 0.5, 3.0, 1.7, 0.37] {
                for origin in [(0.0, 0.0), (3.5, 2.25), (-4.75, 6.5)] {
                    let (width, height) = (40, 30);
                    let mut bytes = canvas_bytes(width, height, scale);
                    let mut canvas = Canvas::new(&mut bytes, width * scale, height * scale, scale);
                    canvas.clear(BLACK);
                    canvas.draw_image(&image, origin, zoom, Rect::new(0, 0, width, height));

                    let across = f64::from(scale);
                    for y in 0..height * scale {
                        for x in 0..width * scale {
                            let source = (
                                ((f64::from(x) + 0.5) / across - origin.0) / zoom,
                                ((f64::from(y) + 0.5) / across - origin.1) / zoom,
                            );
                            if source.0.floor() < 0.0
                                || source.1.floor() < 0.0
                                || source.0.floor() >= f64::from(image.width())
                                || source.1.floor() >= f64::from(image.height())
                            {
                                continue;
                            }
                            if zoom < 1.0 {
                                // Several picture pixels stand behind this one,
                                // and which they are is the averaging test's
                                // business rather than this one's.
                                continue;
                            }
                            let wanted =
                                image.pixel(source.0.floor() as i32, source.1.floor() as i32);
                            assert_eq!(
                                canvas.pixel(x, y),
                                wanted,
                                "at {x},{y} of a {scale}x window, zoom {zoom}, origin {origin:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_picture_is_shown_where_it_was_put_and_at_the_size_it_was_given() {
        let mut image = Image::new(4, 4, RED).expect("a picture");
        image.set(0, 0, WHITE);
        for scale in [1, 2] {
            let mut bytes = canvas_bytes(40, 40, scale);
            let mut canvas = Canvas::new(&mut bytes, 40 * scale, 40 * scale, scale);
            canvas.clear(BLACK);
            canvas.draw_image(&image, (10.0, 10.0), 5.0, Rect::new(0, 0, 40, 40));
            assert_eq!(canvas.logical_pixel(9, 12), BLACK, "outside it, nothing");
            assert_eq!(canvas.logical_pixel(12, 12), WHITE, "its first pixel");
            assert_eq!(canvas.logical_pixel(17, 12), RED, "and its second");
            assert_eq!(canvas.logical_pixel(29, 29), RED, "up to its last");
            assert_eq!(canvas.logical_pixel(31, 31), BLACK, "and no further");
        }
    }

    #[test]
    fn a_transparent_picture_shows_the_pattern_behind_it() {
        let mut image = Image::new(2, 1, TRANSPARENT).expect("a picture");
        image.set(1, 0, RED);
        let mut bytes = canvas_bytes(40, 20, 1);
        let mut canvas = Canvas::new(&mut bytes, 40, 20, 1);
        canvas.clear(BLACK);
        canvas.draw_image(&image, (0.0, 0.0), 16.0, Rect::new(0, 0, 40, 20));
        let squares: std::collections::BTreeSet<u32> =
            (0..16).map(|x| canvas.pixel(x, 4)).collect();
        assert_eq!(squares, [CHECK_LIGHT, CHECK_DARK].into_iter().collect());
        assert_eq!(
            canvas.pixel(20, 4),
            RED,
            "and the opaque half is the picture"
        );
    }

    #[test]
    fn a_half_transparent_pixel_is_shown_over_the_pattern_rather_than_instead_of_it() {
        let image = Image::new(1, 1, 0x80ff_0000).expect("a picture");
        let mut bytes = canvas_bytes(8, 8, 1);
        let mut canvas = Canvas::new(&mut bytes, 8, 8, 1);
        canvas.clear(BLACK);
        canvas.draw_image(&image, (0.0, 0.0), 8.0, Rect::new(0, 0, 8, 8));
        let shown = canvas.pixel(2, 2);
        assert!((shown >> 16) & 0xff > 128, "the red half shows");
        assert!(shown & 0xff > 20, "and so does the pattern under it");
        assert_eq!(shown >> 24, 255, "what the window shows is never clear");
    }

    #[test]
    fn a_picture_shown_smaller_than_itself_averages_rather_than_skips() {
        // A one-pixel checkerboard shown at a quarter of its size has to come
        // out grey. Sampling one pixel of every four would show it as stripes.
        let mut image = Image::new(16, 16, BLACK).expect("a picture");
        for y in 0..16 {
            for x in 0..16 {
                if (x + y) % 2 == 0 {
                    image.set(x, y, WHITE);
                }
            }
        }
        let mut bytes = canvas_bytes(20, 20, 1);
        let mut canvas = Canvas::new(&mut bytes, 20, 20, 1);
        canvas.clear(RED);
        canvas.draw_image(&image, (2.0, 2.0), 0.25, Rect::new(0, 0, 20, 20));
        for x in 2..6 {
            let grey = (canvas.pixel(x, 3) >> 16) & 0xff;
            assert!((100..=160).contains(&grey), "column {x} came out {grey}");
        }
    }

    #[test]
    fn only_the_part_that_was_asked_for_is_drawn() {
        let image = Image::new(20, 20, RED).expect("a picture");
        let mut bytes = canvas_bytes(40, 40, 1);
        let mut canvas = Canvas::new(&mut bytes, 40, 40, 1);
        canvas.clear(BLACK);
        canvas.draw_image(&image, (0.0, 0.0), 1.0, Rect::new(5, 5, 10, 10));
        assert_eq!(canvas.pixel(6, 6), RED);
        assert_eq!(canvas.pixel(4, 6), BLACK, "outside the clip, untouched");
        assert_eq!(canvas.pixel(16, 6), BLACK);
    }

    #[test]
    fn a_picture_is_never_read_outside_itself() {
        let mut image = Image::new(3, 3, RED).expect("a picture");
        image
            .fill(Rect::new(0, 0, 3, 1), WHITE, Paint::Replace)
            .unwrap();
        for zoom in [0.3, 1.0, 7.0] {
            let mut bytes = canvas_bytes(30, 30, 1);
            let mut canvas = Canvas::new(&mut bytes, 30, 30, 1);
            canvas.clear(BLACK);
            canvas.draw_image(&image, (-5.0, -5.0), zoom, Rect::new(0, 0, 30, 30));
            assert_eq!(canvas.pixel(29, 29), BLACK, "past the picture, nothing");
        }
    }
}
