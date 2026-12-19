use super::{weights, Image, TRANSPARENT};

#[test]
fn uniform_translucent_colour_survives_every_resize_direction_and_png() {
    for colour in [0x0140_0000, 0x8001_0000, 0xff40_2351, TRANSPARENT] {
        for (from, to) in [
            ((2, 1), (1, 1)),
            ((1, 2), (1, 1)),
            ((3, 5), (9, 11)),
            ((9, 11), (3, 5)),
            ((130, 7), (65, 3)),
            ((65, 3), (130, 7)),
        ] {
            let resized = Image::new(from.0, from.1, colour)
                .unwrap()
                .resampled(to.0, to.1)
                .unwrap();
            assert!(
                resized.pixels.iter().all(|pixel| *pixel == colour),
                "{colour:x}: {from:?} to {to:?}"
            );
            assert_eq!(
                crate::formats::decode(&crate::formats::encode(&resized).unwrap()).unwrap(),
                resized
            );
        }
    }
}

fn reference(source: &Image, width: i32, height: i32) -> Image {
    let mut output = Image::new(width, height, TRANSPARENT).unwrap();
    for (y, row) in weights(source.height, height).unwrap().iter().enumerate() {
        for (x, column) in weights(source.width, width).unwrap().iter().enumerate() {
            let mut sums = [0.0_f64; 4];
            for (dy, vertical) in row.shares.iter().enumerate() {
                for (dx, horizontal) in column.shares.iter().enumerate() {
                    let pixel = source.pixel(column.start + dx as i32, row.start + dy as i32);
                    let share = horizontal * vertical;
                    let alpha = f64::from(pixel >> 24);
                    sums[3] += alpha * share;
                    for (channel, shift) in [16, 8, 0].iter().enumerate() {
                        sums[channel] += f64::from((pixel >> shift) & 255) * alpha / 255.0 * share;
                    }
                }
            }
            let alpha = sums[3].round() as u32;
            let channel =
                |index: usize| (sums[index] * 255.0 / sums[3]).round().clamp(0.0, 255.0) as u32;
            output.set(
                x as i32,
                y as i32,
                if alpha == 0 {
                    TRANSPARENT
                } else {
                    alpha << 24 | channel(0) << 16 | channel(1) << 8 | channel(2)
                },
            );
        }
    }
    output
}

#[test]
fn tiles_match_a_direct_two_dimensional_filter_across_boundaries() {
    let pixels = (0..79 * 11)
        .map(|index| {
            let alpha = (index * 37 + 19) % 256;
            alpha << 24
                | ((index * 17) % 256) << 16
                | ((index * 11) % 256) << 8
                | ((index * 7) % 256)
        })
        .collect();
    let source = Image::from_argb(79, 11, pixels).unwrap();
    for (width, height) in [(131, 7), (67, 17), (65, 3), (129, 13)] {
        assert_eq!(
            source.resampled(width, height).unwrap(),
            reference(&source, width, height)
        );
    }
}

#[test]
fn rounding_coverage_to_zero_stores_a_fully_transparent_pixel() {
    let source = Image::from_argb(
        4,
        1,
        vec![0x0140_0000, TRANSPARENT, TRANSPARENT, TRANSPARENT],
    )
    .unwrap();
    assert_eq!(source.resampled(1, 1).unwrap().pixel(0, 0), TRANSPARENT);
    let edge = Image::from_argb(2, 1, vec![0xffff_0000, TRANSPARENT]).unwrap();
    assert_eq!(edge.resampled(1, 1).unwrap().pixel(0, 0), 0x80ff_0000);
}
