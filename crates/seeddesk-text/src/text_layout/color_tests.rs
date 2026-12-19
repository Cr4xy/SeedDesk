use super::super::{fonts, raster, shape_line, Direction};
use super::*;

fn emoji(text: &str) -> (FontFace<'static>, u16) {
    let face = fonts::face(fonts::EMOJI).expect("the emoji face is bundled");
    let line = shape_line(
        text,
        std::slice::from_ref(face),
        32.0,
        Direction::Auto,
        None,
    );
    assert_eq!(line.glyphs.len(), 1, "{text:?} is one emoji glyph");
    (face.clone(), line.glyphs[0].glyph)
}

/// Distinct opaque colours an image holds, coarsely binned.
fn colours(image: &ColorImage) -> std::collections::BTreeSet<[u8; 3]> {
    image
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[3] == 255)
        .map(|p| [p[0] >> 5, p[1] >> 5, p[2] >> 5])
        .collect()
}

#[test]
fn an_emoji_is_painted_in_its_own_colours() {
    let (face, glyph) = emoji("😀");
    assert!(has_color(&face, glyph));
    let image = rasterize_color(&face, glyph, 32.0).unwrap();
    assert!(image.width > 20 && image.width <= 40, "{image:?}");
    assert!(image.height > 20 && image.height <= 40);
    assert_eq!(image.rgba.len(), (image.width * image.height * 4) as usize);
    let seen = colours(&image);
    // The face is yellow-orange and the eyes and mouth are dark.
    assert!(
        seen.iter().any(|[r, g, b]| *r >= 6 && *g >= 4 && *b <= 2),
        "{seen:?}"
    );
    assert!(
        seen.iter().any(|[r, g, b]| *r <= 3 && *g <= 3 && *b <= 3),
        "{seen:?}"
    );
    // Premultiplied: no channel exceeds its alpha.
    assert!(image
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]));
    assert_eq!(rasterize_color(&face, glyph, 32.0).unwrap(), image);
}

#[test]
fn sequences_shape_to_one_colour_glyph() {
    for sequence in ["🇩🇪", "👍🏽", "👩\u{200d}💻", "1\u{fe0f}\u{20e3}"] {
        let (face, glyph) = emoji(sequence);
        let image = rasterize_color(&face, glyph, 24.0).unwrap();
        assert!(colours(&image).len() >= 2, "{sequence:?}");
    }
    // The German flag's stripes are black, red and gold from top to bottom.
    let (face, glyph) = emoji("🇩🇪");
    let image = rasterize_color(&face, glyph, 48.0).unwrap();
    let at = |y: i32| {
        let o = ((y * image.width + image.width / 2) * 4) as usize;
        [
            image.rgba[o],
            image.rgba[o + 1],
            image.rgba[o + 2],
            image.rgba[o + 3],
        ]
    };
    let rows: Vec<_> = (0..image.height).map(at).filter(|p| p[3] == 255).collect();
    let (top, bottom) = (rows[rows.len() / 6], rows[rows.len() * 5 / 6]);
    assert!(top[0] < 80 && top[1] < 80 && top[2] < 80, "{top:?}");
    assert!(
        bottom[0] > 180 && bottom[1] > 140 && bottom[2] < 90,
        "{bottom:?}"
    );
}

#[test]
fn the_shared_rasterizer_answers_colour_with_a_matching_silhouette() {
    let (face, glyph) = emoji("🎉");
    let mask = raster::rasterize(&face, glyph, 40.0).unwrap();
    let color = mask.color.as_ref().unwrap();
    assert_eq!(color.len(), mask.mask.len() * 4);
    assert!(mask
        .mask
        .iter()
        .zip(color.as_chunks::<4>().0.iter())
        .all(|(alpha, pixel)| *alpha == pixel[3]));
    assert!(mask.advance > 30.0);
    let text = FontFace::from_bytes(
        super::super::FaceId(1),
        include_bytes!("../../fonts/DejaVuSans.ttf"),
        0,
    )
    .unwrap();
    let a = text.glyph_index('a').unwrap();
    assert!(!has_color(&text, a));
    assert!(raster::rasterize(&text, a, 40.0).unwrap().color.is_none());
}

#[test]
fn colour_glyphs_stay_within_their_memory_bound() {
    let (face, glyph) = emoji("😀");
    assert!(rasterize_color(&face, glyph, 1500.0).is_none());
    assert!(rasterize_color(&face, glyph, f32::NAN).is_none());
    assert!(rasterize_color(&face, glyph, 0.0).is_none());
    let side = (MAX_COLOR_PIXELS as f32).sqrt();
    assert!(rasterize_color(&face, glyph, side * 0.6).is_some());
}

#[test]
fn coverage_outside_the_image_never_reaches_other_rows() {
    let mut coverage = Coverage::new(4, 3, Transform::IDENTITY);
    // A box from x = -5 to 2.5 and y = 1 to 9: rows 1 and 2, columns 0-2.
    coverage.move_to(-5.0, 1.0);
    coverage.line_to(2.5, 1.0);
    coverage.line_to(2.5, 9.0);
    coverage.line_to(-5.0, 9.0);
    coverage.close();
    let mut pixels = [[0.0_f32; 4]; 3];
    coverage.resolve(|x, y, value| pixels[y][x] = value);
    assert_eq!(pixels[0], [0.0; 4]);
    for row in &pixels[1..] {
        assert!((row[0] - 1.0).abs() < 1e-4 && (row[1] - 1.0).abs() < 1e-4);
        assert!((row[2] - 0.5).abs() < 1e-4, "{row:?}");
        assert_eq!(row[3], 0.0);
    }
}

#[test]
fn composite_modes_follow_the_compositing_specification() {
    let red = [1.0, 0.0, 0.0, 1.0];
    let half_blue = [0.0, 0.0, 0.5, 0.5];
    assert_eq!(
        composite(CompositeMode::SrcOver, half_blue, red),
        [0.5, 0.0, 0.5, 1.0]
    );
    assert_eq!(composite(CompositeMode::DestOver, half_blue, red), red);
    assert_eq!(composite(CompositeMode::Clear, half_blue, red), [0.0; 4]);
    assert_eq!(composite(CompositeMode::SrcIn, half_blue, red), half_blue);
    assert_eq!(
        composite(CompositeMode::DestOut, half_blue, red),
        [0.5, 0.0, 0.0, 0.5]
    );
    let grey = [0.5, 0.5, 0.5, 1.0];
    assert_eq!(
        composite(CompositeMode::Multiply, grey, red),
        [0.5, 0.0, 0.0, 1.0]
    );
    assert_eq!(
        composite(CompositeMode::Screen, grey, red),
        [1.0, 0.5, 0.5, 1.0]
    );
    let luminous = composite(CompositeMode::HslLuminosity, grey, red);
    assert!((lum([luminous[0], luminous[1], luminous[2]]) - 0.5).abs() < 1e-4);
}

#[test]
fn colour_lines_pad_repeat_and_reflect() {
    let line = |extend| ColorLine {
        stops: vec![(0.0, [0.0, 0.0, 0.0, 1.0]), (1.0, [1.0, 1.0, 1.0, 1.0])],
        extend,
    };
    assert_eq!(line(Extend::Pad).at(1.5)[0], 1.0);
    assert!((line(Extend::Repeat).at(1.25)[0] - 0.25).abs() < 1e-6);
    assert!((line(Extend::Reflect).at(1.25)[0] - 0.75).abs() < 1e-6);
    assert!((line(Extend::Pad).at(0.5)[0] - 0.5).abs() < 1e-6);
    assert_eq!(line(Extend::Pad).at(f32::NAN), [0.0; 4]);
}
