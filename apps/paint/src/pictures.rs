//! Paint renders pictures row-by-row via [`Canvas::device_row`] and [`laid_over_covered`] for
//! edge-rounding parity while handling millions of pixels/frame.
//! Magnified images use nearest-neighbour over a transparency checkerboard; downscaled images
//! average pixels.

use seeddesk_app_drawing::canvas::laid_over_covered;

use crate::canvas::Canvas;
use crate::geom::Rect;
use crate::image::{self, Image};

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
    /// Answers the box, in buffer pixels, whose every pixel is the picture's.
    fn draw_image(&mut self, image: &Image, origin: (f64, f64), zoom: f64, clip: Rect) -> Rect;

    /// Overlay `image` directly over existing canvas content without the transparency checkerboard.
    /// Used for floating pasted selections so transparent regions show the underlying picture
    /// rather than "empty".
    fn overlay_image(&mut self, image: &Image, origin: (f64, f64), zoom: f64, clip: Rect);
}

impl Pictures for Canvas<'_> {
    fn draw_image(&mut self, image: &Image, origin: (f64, f64), zoom: f64, clip: Rect) -> Rect {
        show(self, image, origin, zoom, clip, true)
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
) -> Rect {
    let zoom = zoom.max(f64::MIN_POSITIVE);
    let (width, height) = canvas.size();
    let area = canvas.device(clip.intersect(Rect::new(0, 0, width, height)));
    let scale = f64::from(canvas.scale());
    let samples = if zoom >= 1.0 {
        1
    } else {
        (1.0 / zoom).round().clamp(1.0, 3.0) as usize
    };
    let step = 1.0 / (samples as f64 * scale * zoom);
    // Two divisions per pixel dominate multi-million-pixel frame cost; [`Dividing`] replaces
    // power-of-two divisions with exact reciprocal multiplies
    // (which covers resting output scales 1 or 2 and 100% zoom with bit-identical arithmetic).
    let by_scale = Dividing::by(scale);
    let by_zoom = Dividing::by(zoom);
    let source = |at: i32, from: f64| by_zoom.applied(by_scale.applied(f64::from(at) + 0.5) - from);
    let standing = |(from, to): (i32, i32), origin: f64, length: i32| {
        let end = f64::from(length).mul_add(zoom, origin);
        standing(
            (from, to),
            (origin * scale, end * scale),
            |at| source(at, origin),
            f64::from(length),
        )
    };
    let (left, right) = standing((area.x, area.right()), origin.0, image.width());
    let (top, bottom) = standing((area.y, area.bottom()), origin.1, image.height());
    let picture = Rect::between((left, top), (right, bottom));
    // What this frame paints of it: nothing is worked out for the margins round the picture, nor
    // for a part of the window that stays as it is.
    let painted = picture.intersect(canvas.reach());
    if painted.is_empty() {
        return picture;
    }
    let square = CHECK * canvas.scale();
    // The theme is asked once for each of the pattern's colours, not for every pixel.
    let pattern = pattern.then(|| (role_check_light(), role_check_dark()));
    let checker = |odd_column: bool, odd_row: bool| {
        pattern.map(|(light, dark)| if odd_column == odd_row { light } else { dark })
    };
    // Precompute each window column's source columns and checkerboard parity once before the row
    // loop, eliminating repeated divisions, bounds checks, and rounding across hundreds of rows.
    let across = painted.x..painted.right();
    let odd: Vec<bool> = across.clone().map(|x| odd_square(x, square)).collect();
    let columns: Vec<usize> = across
        .flat_map(|x| sampled(source(x, origin.0), step, samples, image.width()))
        .collect();
    let mut rows: Vec<&[u32]> = Vec::with_capacity(samples);
    for y in painted.y..painted.bottom() {
        rows.clear();
        rows.extend(
            sampled(source(y, origin.1), step, samples, image.height())
                .filter_map(|row| image.row(row as i32)),
        );
        let odd_row = odd_square(y, square);
        let Some((_, row)) = canvas.device_row(y, painted.x, painted.right()) else {
            continue;
        };
        let checker = |odd: bool| checker(odd, odd_row);
        match samples {
            2 => lay_averages::<2>(row, &rows, &columns, &odd, checker),
            3 => lay_averages::<3>(row, &rows, &columns, &odd, checker),
            _ => {
                let Some(picture) = rows.first() else {
                    continue;
                };
                let places = row.chunks_exact_mut(4).zip(&odd);
                for ((place, odd), column) in places.zip(&columns) {
                    lay_picture_pixel(place, picture[*column], checker(*odd));
                }
            }
        }
    }
    picture
}

/// Lay one row of a picture shown smaller, each pixel of it what `N` of `rows` and `N` of
/// `columns` come to. Built once for each `N`, because that many million times a frame it counts
/// that the sums and what they are divided by are known beforehand.
fn lay_averages<const N: usize>(
    row: &mut [u8],
    rows: &[&[u32]],
    columns: &[usize],
    odd: &[bool],
    checker: impl Fn(bool) -> Option<u32>,
) {
    let Ok(rows) = <[&[u32]; N]>::try_from(rows) else {
        return;
    };
    let places = row.chunks_exact_mut(4).zip(odd);
    for ((place, odd), columns) in places.zip(columns.chunks_exact(N)) {
        let columns = columns.try_into().expect("a chunk of that many columns");
        lay_picture_pixel(place, average(rows, columns), checker(*odd));
    }
}

/// The run of pixels between `from` and `to` whose middles `source` puts inside a picture `length`
/// long, which only ever goes up along them. `guess` is where its ends come out by arithmetic
/// that may round otherwise.
fn standing(
    (from, to): (i32, i32),
    guess: (f64, f64),
    source: impl Fn(i32) -> f64,
    length: f64,
) -> (i32, i32) {
    let within = |at: f64| at.clamp(f64::from(from), f64::from(to).max(f64::from(from))) as i32;
    let mut first = within(guess.0);
    while first > from && source(first - 1) >= 0.0 {
        first -= 1;
    }
    while first < to && source(first) < 0.0 {
        first += 1;
    }
    let mut last = within(guess.1).max(first);
    while last < to && source(last) < length {
        last += 1;
    }
    while last > first && source(last - 1) >= length {
        last -= 1;
    }
    (first, last)
}

/// The picture pixels, along one axis, mixed into the window pixel whose middle stands at `at`:
/// `samples` of them, `step` apart. The outermost stay inside the picture, so that it does not
/// fade at its border.
fn sampled(at: f64, step: f64, samples: usize, length: i32) -> impl Iterator<Item = usize> {
    let middle = (samples as f64 - 1.0) / 2.0;
    (0..samples).map(move |sample| {
        let at = at + (sample as f64 - middle) * step;
        (at as i32).clamp(0, length - 1) as usize
    })
}

fn odd_square(along: i32, square: i32) -> bool {
    (along / square) % 2 != 0
}

/// `colour` over `checker`, or over what is there already when the picture has no pattern.
fn lay_picture_pixel(place: &mut [u8], colour: u32, checker: Option<u32>) {
    let opacity = colour >> 24;
    if opacity == 0xff {
        place.copy_from_slice(&colour.to_le_bytes());
        return;
    }
    if let Some(checker) = checker {
        place.copy_from_slice(&checker.to_le_bytes());
    }
    if opacity > 0 {
        laid_over_covered(place, 0xff00_0000 | (colour & 0x00ff_ffff), opacity as u8);
        // theme-ratchet: content
    }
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

/// What the pixels where `columns` cross `rows` come to together, mixed premultiplied so a
/// transparent neighbour lightens rather than darkens.
#[inline]
fn average<const N: usize>(rows: [&[u32]; N], columns: &[usize; N]) -> u32 {
    let counted = (N * N) as u32;
    // Two channels share one number, with room for the sums of every pixel mixed here.
    let mut opaque = 0xff;
    let mut halves = [0u32; 2];
    for row in rows {
        for column in columns {
            let colour = row[*column];
            opaque &= colour >> 24;
            halves[0] += colour & 0x00ff_00ff;
            halves[1] += (colour >> 8) & 0xff;
        }
    }
    if opaque == 0xff {
        let channel = |sum: u32| (2 * sum + counted) / (2 * counted);
        return 0xff00_0000 // theme-ratchet: content
            | channel(halves[0] >> 16) << 16
            | channel(halves[1]) << 8
            | channel(halves[0] & 0xffff);
    }
    let mut sums = [0.0f64; 4];
    for row in rows {
        for column in columns {
            let colour = row[*column];
            let alpha = f64::from(colour >> 24) / 255.0;
            sums[0] += f64::from((colour >> 16) & 0xff) * alpha;
            sums[1] += f64::from((colour >> 8) & 0xff) * alpha;
            sums[2] += f64::from(colour & 0xff) * alpha;
            sums[3] += f64::from(colour >> 24);
        }
    }
    let counted = f64::from(counted);
    let alpha = sums[3] / counted;
    if alpha.round() <= 0.0 {
        return image::TRANSPARENT;
    }
    let channel = |sum: f64| (sum / counted * 255.0 / alpha).round().clamp(0.0, 255.0) as u32;
    (alpha.round().clamp(0.0, 255.0) as u32) << 24
        | channel(sums[0]) << 16
        | channel(sums[1]) << 8
        | channel(sums[2])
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
    fn pixels_that_average_to_nothing_show_no_colour_of_their_own() {
        let mut faint = Image::new(4, 4, TRANSPARENT).unwrap();
        faint.set(1, 1, 0x03ff_0000);
        let rows = [0, 1, 2, 3].map(|y| faint.row(y).unwrap());
        assert_eq!(average(rows, &[0, 1, 2, 3]), TRANSPARENT);
    }

    fn opaque_averages_round_as_the_mean_does<const N: usize>() {
        let mut seed = 7u32;
        for _ in 0..2_000 {
            let pixels: [[u32; N]; N] = std::array::from_fn(|_| {
                std::array::from_fn(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    0xff00_0000 | seed >> 8 // theme-ratchet: content
                })
            });
            let rows: [&[u32]; N] = std::array::from_fn(|row| pixels[row].as_slice());
            let shown = average(rows, &std::array::from_fn(|column| column));
            for shift in [0, 8, 16] {
                let channels = pixels.iter().flatten().map(|pixel| (pixel >> shift) & 0xff);
                let mean = f64::from(channels.sum::<u32>()) / (N * N) as f64;
                assert_eq!(f64::from((shown >> shift) & 0xff), mean.round());
            }
            assert_eq!(shown >> 24, 255);
        }
    }

    #[test]
    fn what_is_opaque_averages_to_what_the_weighted_mix_comes_to() {
        opaque_averages_round_as_the_mean_does::<2>();
        opaque_averages_round_as_the_mean_does::<3>();
    }

    #[test]
    fn the_box_a_picture_answers_is_exactly_what_it_painted() {
        let image = Image::new(23, 17, RED).expect("a picture");
        for scale in [1, 2, 3] {
            for zoom in [1.0, 2.0, 0.5, 3.0, 1.7, 0.37, 0.031] {
                for origin in [(0.0, 0.0), (3.5, 2.25), (-4.75, 6.5), (80.0, 1.0)] {
                    let (width, height) = (40, 30);
                    let mut bytes = canvas_bytes(width, height, scale);
                    let mut canvas = Canvas::new(&mut bytes, width * scale, height * scale, scale);
                    canvas.clear(BLACK);
                    let clip = Rect::new(1, 2, 37, 25);
                    let shown = canvas.draw_image(&image, origin, zoom, clip);
                    for y in 0..height * scale {
                        for x in 0..width * scale {
                            let painted = canvas.pixel(x, y) == RED;
                            assert_eq!(
                                painted,
                                shown.holds_pixel(x, y),
                                "{x},{y} at {scale}x, zoom {zoom}, origin {origin:?}"
                            );
                        }
                    }
                }
            }
        }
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
