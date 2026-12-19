use super::*;

fn outline_bounds(m: GlyphMetrics) -> glyph_bounds::Rect {
    glyph_bounds::Rect {
        left: m.xmin as f32,
        top: -(m.height as f32) - m.ymin as f32,
        width: m.width as f32,
        height: m.height as f32,
    }
}
fn indexed_visible(
    index: &Arc<glyph_bounds::GlyphBoundsIndex>,
    area: Area,
    margin: f32,
) -> Arc<seeddesk_ui::text_layout::LineLayout> {
    let mut query = index.query(
        glyph_bounds::Rect {
            left: area.x as f32,
            top: area.y as f32,
            width: area.width as f32,
            height: area.height as f32,
        },
        margin,
    );
    while query.advance(4096).unwrap() {}
    let indices = query.finish().unwrap();
    let line = index.line();
    Arc::new(seeddesk_ui::text_layout::LineLayout {
        glyphs: indices
            .into_iter()
            .map(|i| line.glyphs[i].clone())
            .collect(),
        width: line.width,
        source_len: line.source_len,
        ascent: line.ascent,
        descent: line.descent,
        ..Default::default()
    })
}

#[test]
fn gpu_glyph_cache_tracks_the_resolved_face_across_interface_font_switches() {
    use crate::test_support::test_font;
    use seeddesk_ui::appearance::{self, InterfaceFont, Snapshot};

    struct Restore(Snapshot);
    impl Drop for Restore {
        fn drop(&mut self) {
            appearance::adopt(self.0.clone());
        }
    }
    let _restore = Restore(appearance::current());
    let mut snapshot = Snapshot::default();
    appearance::adopt(snapshot.clone());
    let font = test_font();
    let mut originals = Vec::new();
    for character in ['A', 'é', '🎨', ' ', '\u{10ffff}'] {
        for size in [14.0, 17.5, 28.0] {
            for (bold, italic) in [(false, false), (true, false), (false, true), (true, true)] {
                let emphasis = Emphasis {
                    bold,
                    italic,
                    ..Emphasis::default()
                };
                let glyph = font.gpu_glyph(character, size, emphasis);
                let shaped = font.layout_line(&character.to_string(), size);
                let identity = shaped.glyphs.first().map(|g| (g.face, g.glyph));
                originals.push((character, size, emphasis, identity, glyph));
            }
        }
    }
    for face in [
        InterfaceFont::Serif,
        InterfaceFont::Sans,
        InterfaceFont::Original,
    ] {
        snapshot.preferences.interface_font = face;
        appearance::adopt(snapshot.clone());
        let fresh = test_font();
        for (character, size, emphasis, original_face, original) in &originals {
            let actual = font.gpu_glyph(*character, *size, *emphasis);
            let expected = fresh.gpu_glyph(*character, *size, *emphasis);
            assert_eq!(
                (actual.left, actual.top, actual.advance),
                (expected.left, expected.top, expected.advance)
            );
            match (&actual.image, &expected.image) {
                (Some(actual), Some(expected)) => {
                    assert_eq!(
                        (actual.width, actual.height),
                        (expected.width, expected.height)
                    );
                    assert_eq!(
                        actual.rgba, expected.rgba,
                        "{character} at {size}, {face:?}, {emphasis:?}"
                    );
                    let again = font.gpu_glyph(*character, *size, *emphasis).image.unwrap();
                    assert!(
                        Arc::ptr_eq(actual, &again),
                        "unchanged faces reuse their GPU images"
                    );
                    let shaped = font.layout_line(&character.to_string(), *size);
                    if shaped.glyphs.first().map(|g| (g.face, g.glyph)) == *original_face {
                        assert!(
                            Arc::ptr_eq(actual, original.image.as_ref().unwrap()),
                            "returning faces and fallbacks reuse their GPU images"
                        );
                    } else {
                        assert!(
                            !Arc::ptr_eq(actual, original.image.as_ref().unwrap()),
                            "a changed face must not reuse the original glyph image"
                        );
                    }
                }
                (None, None) => {}
                _ => panic!("glyph coverage differs for {character} at {size}, {face:?}"),
            }
        }
    }
}

#[test]
fn a_theme_s_face_draws_before_the_ordinary_one_and_the_fallbacks_stay_behind_it() {
    use crate::test_support::test_font;
    use seeddesk_ui::appearance::theme::{Face, Faces, Published, Theme, ThemeName};
    use seeddesk_ui::appearance::{self, Accent, InterfaceFont, Snapshot};

    struct Restore(Snapshot);
    impl Drop for Restore {
        fn drop(&mut self) {
            appearance::adopt(self.0.clone());
        }
    }
    let _restore = Restore(appearance::current());
    appearance::adopt(Snapshot::default());
    let font = test_font();
    for drawn in [&font, font.heading()] {
        assert_eq!(drawn.glyph('A').0.id, font.shape.id(), "Original");
    }
    let original_advance = font.metrics('A', 20.0).advance_width;

    let mut theme = Theme::original();
    theme.name = "faces".to_owned();
    theme.label = "Faces".to_owned();
    theme.typography.faces = Faces {
        interface: Face::SpaceGrotesk,
        heading: Face::Orbitron,
        display: Face::Original,
        monospace: Face::Original,
    };
    let mut snapshot = Snapshot::default();
    snapshot.preferences.theme = ThemeName::new("faces").expect("a name");
    snapshot.theme = Some(Arc::new(Published {
        accent: Accent::ORIGINAL,
        theme,
    }));
    appearance::adopt(snapshot.clone());
    assert_eq!(
        font.glyph('A').0.id,
        text_layout::theme_shape(Face::SpaceGrotesk).unwrap().id
    );
    assert_eq!(
        font.heading().glyph('A').0.id,
        text_layout::theme_shape(Face::Orbitron).unwrap().id
    );
    assert_ne!(font.metrics('A', 20.0).advance_width, original_advance);
    // Orbitron writes Latin only.
    assert_eq!(font.heading().glyph('Ж').0.id, font.shape.id());
    for (character, fallback) in [
        ('🎨', seeddesk_ui::text_layout::fonts::EMOJI),
        ('𝔤', seeddesk_ui::text_layout::fonts::MATH),
        ('漢', seeddesk_ui::text_layout::fonts::CJK),
    ] {
        for drawn in [&font, font.heading()] {
            assert_eq!(drawn.glyph(character).0.id, fallback, "{character}");
        }
    }

    snapshot.preferences.interface_font = InterfaceFont::Serif;
    appearance::adopt(snapshot);
    for drawn in [&font, font.heading()] {
        assert_eq!(
            drawn.glyph('A').0.id,
            text_layout::theme_shape(Face::DejavuSerif).unwrap().id,
            "the person's choice wins"
        );
    }
}

// Preserve the pixel-by-pixel implementation as an independent rendering
// oracle for the span optimization, including fractional-scale edge rounding.
fn reference_rounded_rect(canvas: &mut Canvas<'_>, area: Area, radius: i32, clip: Range<i32>) {
    let radius = radius.clamp(0, area.width.min(area.height) / 2);
    let left = canvas.device(area.x);
    let top = canvas.device(area.y);
    let width = canvas.device(area.x + area.width) - left;
    let height = canvas.device(area.y + area.height) - top;
    let radius = canvas.device(radius);
    let clip = canvas.device(clip.start)..canvas.device(clip.end);
    for y in 0..height {
        if !clip.contains(&(top + y)) {
            continue;
        }
        let corner_row = y < radius || y >= height - radius;
        for x in 0..width {
            if !corner_row || (x >= radius && x < width - radius) {
                set_pixel(canvas, left + x, top + y, Color(93, 137, 201));
            } else {
                let coverage = corner_coverage(x, y, width, height, radius);
                if coverage > 0 {
                    blend_pixel(canvas, left + x, top + y, Color(93, 137, 201), coverage);
                }
            }
        }
    }
}

#[test]
fn opaque_spans_preserve_clipped_and_fractionally_scaled_pixels() {
    for scale in [0.75, 1.0, 1.25, 1.5, 2.0] {
        for (x, y) in [
            (-40, -30),
            (-9, -5),
            (0, 0),
            (1, 1),
            (13, 11),
            (31, 23),
            (50, 50),
        ] {
            for (width, height) in [(1, 1), (2, 2), (7, 9), (44, 37)] {
                let area = Area {
                    x,
                    y,
                    width,
                    height,
                };
                for radius in [0, 1, 8] {
                    for clip in [
                        i32::MIN..i32::MAX,
                        3..19,
                        17..17,
                        Range { start: 19, end: 3 },
                    ] {
                        // Include a short backing slice to preserve the old
                        // primitive's treatment of every addressable pixel.
                        for bytes in [32 * 24 * 4, 32 * 17 * 4 + 7] {
                            let mut expected = vec![61; bytes];
                            let mut actual = expected.clone();
                            let mut canvas = Canvas::over(&mut expected, 32, 24, scale);
                            reference_rounded_rect(&mut canvas, area, radius, clip.clone());
                            canvas.pixels = &mut actual;
                            rounded_rect_clipped(
                                &mut canvas,
                                x,
                                y,
                                width,
                                height,
                                radius,
                                Color(93, 137, 201),
                                clip.start,
                                clip.end,
                            );
                            assert_eq!(actual, expected,
                                "area={area:?} radius={radius} scale={scale} clip={clip:?} bytes={bytes}");
                        }
                    }
                }
                let mut expected = vec![61; 32 * 24 * 4];
                let mut actual = expected.clone();
                let mut canvas = Canvas::over(&mut expected, 32, 24, scale);
                for py in canvas.device(y)..canvas.device(y + height) {
                    for px in canvas.device(x)..canvas.device(x + width) {
                        set_pixel(&mut canvas, px, py, Color(93, 137, 201));
                    }
                }
                canvas.pixels = &mut actual;
                fill_rect(&mut canvas, x, y, width, height, Color(93, 137, 201));
                assert_eq!(actual, expected, "opaque area={area:?} scale={scale}");
            }
        }
    }
}

#[test]
fn opaque_spans_clip_very_large_offscreen_rectangles_before_painting() {
    let mut pixels = vec![0; 32 * 24 * 4];
    let mut canvas = Canvas::over(&mut pixels, 32, 24, 1.0);
    fill_rect(
        &mut canvas,
        -1_000_000,
        -1_000_000,
        2_000_000,
        2_000_000,
        Color(1, 2, 3),
    );
    assert!(canvas
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .all(|pixel| *pixel == [3, 2, 1, 255]));
    rounded_rect(
        &mut canvas,
        -1_000_000,
        -1_000_000,
        2_000_000,
        2_000_000,
        20,
        Color(4, 5, 6),
    );
    assert!(canvas
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .all(|pixel| *pixel == [6, 5, 4, 255]));
}

/// High contrast moves a colour the same way on both canvases, an area dark
/// and text light, leaves a picture alone, and a pass after it was turned on
/// paints what the pass before it skipped.
#[test]
fn an_emoji_is_drawn_in_its_own_colours_on_both_canvases() {
    seeddesk_test_seal::seal_test!();
    let font = crate::test_support::test_font();
    let line = font.layout_line("😀", 24.0);
    let paint = |color: Color| {
        let mut pixels = vec![0; 64 * 48 * 4];
        let mut canvas = Canvas::over(&mut pixels, 64, 48, 1.0);
        fill_rect(&mut canvas, 0, 0, 64, 48, Color(128, 128, 128));
        draw_layout(
            &mut canvas,
            &font,
            8,
            34,
            &line,
            0..line.source_len,
            24.0,
            color,
            Default::default(),
            0,
            48,
        );
        pixels
    };
    let white = paint(Color(255, 255, 255));
    assert_eq!(
        white,
        paint(Color(0, 0, 0)),
        "the text colour does not tint it"
    );
    // Stored blue, green, red: the face is warm yellow.
    assert!(
        white
            .as_chunks::<4>()
            .0
            .iter()
            .any(|[blue, green, red, _]| *red > 200 && *green > 150 && *blue < 100),
        "no yellow was drawn"
    );
    let glyph = &line.glyphs[0];
    let gpu = font.gpu_indexed_glyph(glyph.face, glyph.glyph, 24.0, Default::default());
    assert!(gpu.colored, "the atlas is told to leave it untinted");
    let image = gpu.image.expect("an emoji has pixels");
    assert!(image
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .any(|[red, green, blue, alpha]| *alpha == 255
            && *red > 200
            && *green > 150
            && *blue < 100));
    let mut scene = gpu_scene::Scene::default();
    let mut canvas = Canvas::gpu(64, 48, 1.0, &mut scene);
    draw_layout(
        &mut canvas,
        &font,
        8,
        34,
        &line,
        0..line.source_len,
        24.0,
        Color(0, 0, 0),
        Default::default(),
        0,
        48,
    );
    assert!(scene.commands.iter().any(|command| matches!(
        command,
        gpu_scene::Command::Draw(quad) if quad.image.is_some() && quad.color[..3] == [1.0, 1.0, 1.0]
    )));
}

/// A line drawn onto the graphics card without its bounds draws what the
/// processor does wherever a clip or an edge of the window cuts it, and a line
/// that stands clear of both draws nothing and rasterizes nothing.
#[test]
fn text_cut_by_a_clip_is_drawn_alike_on_both_canvases() {
    const WIDTH: i32 = 120;
    const HEIGHT: i32 = 60;
    let font = crate::test_support::test_font();
    let ink = Color(255, 255, 255);
    for scale in [1.0_f32, 1.5, 2.0] {
        for (bold, italic) in [(false, false), (true, false), (false, true), (true, true)] {
            let emphasis = Emphasis {
                bold,
                italic,
                ..Emphasis::default()
            };
            for (x, baseline) in [(4, 20), (-9, 20), (50, 20), (4, 2), (4, 36), (4, 70)] {
                for (clip_top, clip_bottom) in [(0, 60), (10, 60), (0, 14), (14, 15), (30, 30)] {
                    let line = font.layout_line("jÀfgy", 16.0);
                    let draw = |canvas: &mut Canvas<'_>| {
                        draw_layout(
                            canvas,
                            &font,
                            x,
                            baseline,
                            &line,
                            0..line.source_len,
                            16.0,
                            ink,
                            emphasis,
                            clip_top,
                            clip_bottom,
                        );
                    };
                    let mut pixels = vec![0; (WIDTH * HEIGHT * 4) as usize];
                    draw(&mut Canvas::over(&mut pixels, WIDTH, HEIGHT, scale));
                    let mut scene = gpu_scene::Scene::default();
                    draw(&mut Canvas::gpu(WIDTH, HEIGHT, scale, &mut scene));

                    let mut composed = vec![0; pixels.len()];
                    let mut canvas = Canvas::over(&mut composed, WIDTH, HEIGHT, 1.0);
                    for command in &scene.commands {
                        let gpu_scene::Command::Draw(quad) = command else {
                            panic!("text is drawn as images: {command:?}");
                        };
                        let image = quad.image.as_ref().expect("a glyph's image");
                        for y in quad.rect.top..quad.rect.bottom {
                            for x in quad.rect.left..quad.rect.right {
                                let column = (x - quad.rect.left) as usize;
                                let row = (y - quad.rect.top) as usize;
                                let at = (row * image.width as usize + column) * 4 + 3;
                                let alpha = image.rgba[at];
                                if alpha > 0 && quad.clip.contains(x, y) {
                                    blend_pixel(&mut canvas, x, y, ink, alpha);
                                }
                            }
                        }
                    }
                    assert_eq!(
                        composed, pixels,
                        "at {x},{baseline} in {clip_top}..{clip_bottom}, {scale} {emphasis:?}"
                    );
                }
            }
        }
    }

    let untouched = crate::test_support::test_font();
    let line = untouched.layout_line("jÀfgy", 16.0);
    let mut scene = gpu_scene::Scene::default();
    let mut canvas = Canvas::gpu(WIDTH, HEIGHT, 1.0, &mut scene);
    for (x, baseline, clip_top, clip_bottom) in [
        (4, 200, 0, 60),
        (4, 40, 0, 10),
        (4, 20, 30, 30),
        (500, 20, 0, 60),
    ] {
        draw_layout(
            &mut canvas,
            &untouched,
            x,
            baseline,
            &line,
            0..line.source_len,
            16.0,
            ink,
            Emphasis::default(),
            clip_top,
            clip_bottom,
        );
    }
    assert!(scene.commands.is_empty());
    assert!(untouched.rasters.lock().unwrap().is_empty());
}

#[test]
fn high_contrast_moves_both_canvases_alike() {
    use seeddesk_ui::appearance::{self, Ink, Snapshot};

    struct Restore(Snapshot);
    impl Drop for Restore {
        fn drop(&mut self) {
            appearance::adopt(self.0.clone());
        }
    }
    let _restore = Restore(appearance::current());
    let surface = Color(27, 30, 36);
    let text = Color(220, 224, 232);
    let paint = |high_contrast: bool| {
        let mut snapshot = Snapshot::default();
        snapshot.preferences.high_contrast = high_contrast;
        appearance::adopt(snapshot);
        let mut pixels = vec![0; 4 * 4 * 4];
        let mut canvas = Canvas::over(&mut pixels, 4, 4, 1.0);
        fill_rect(&mut canvas, 0, 0, 4, 3, surface);
        canvas.inked(Ink::Text, |canvas| {
            set_pixel(canvas, 0, 3, text);
            blend_pixel(canvas, 1, 3, text, 255);
        });
        set_picture_pixel(&mut canvas, 2, 3, surface);
        let mut scene = gpu_scene::Scene::default();
        let mut gpu = Canvas::gpu(4, 4, 1.0, &mut scene);
        fill_rect(&mut gpu, 0, 0, 4, 3, surface);
        let quad = match scene.commands.first() {
            Some(gpu_scene::Command::Draw(quad)) => quad.color,
            other => panic!("the fill is one quad: {other:?}"),
        };
        (pixels, quad)
    };
    let (plain, plain_quad) = paint(false);
    assert_eq!(
        &plain[..3],
        &[36, 30, 27],
        "an ordinary window keeps its colours"
    );
    let (contrasted, quad) = paint(true);
    assert_eq!(&contrasted[..3], &[0, 0, 0], "an area goes to black");
    assert_eq!(
        quad[..3],
        [0.0, 0.0, 0.0],
        "the GPU canvas draws the same black"
    );
    assert_ne!(quad, plain_quad);
    let text_pixel = &contrasted[(3 * 4) * 4..(3 * 4) * 4 + 3];
    // The pixel is stored blue, green, red; text is lifted until it looks
    // as light as the text ink's level, keeping its hue.
    let level = 0.0722 * f64::from(text_pixel[0])
        + 0.7152 * f64::from(text_pixel[1])
        + 0.2126 * f64::from(text_pixel[2]);
    assert!(level >= 234.0, "text goes towards white: {text_pixel:?}");
    assert_eq!(
        &contrasted[(3 * 4 + 1) * 4..(3 * 4 + 1) * 4 + 3],
        text_pixel,
        "a blended pixel moves exactly as a set one"
    );
    assert_eq!(
        &contrasted[(3 * 4 + 2) * 4..(3 * 4 + 2) * 4 + 3],
        &[36, 30, 27],
        "a picture keeps its own colours"
    );
}

// Focused evidence for the paragraph adapter; removed after the compressed
// contract is settled, leaving the existing extreme draft regressions.
#[test]
fn international_paragraph_extreme_adoption_probe() {
    seeddesk_test_seal::seal_test!();
    let font = crate::test_support::test_font();
    for text in [
        " ".repeat(5_000_000),
        format!("a{}", "\u{301}".repeat(1_000_000)),
    ] {
        let paragraph = seeddesk_ui::text_layout::Paragraph::new(
            Arc::from(text.as_str()),
            seeddesk_ui::text_layout::Direction::Auto,
        );
        println!(
            "paragraph source={} graphemes={} retained={}",
            text.len(),
            paragraph.grapheme_boundaries().len() - 1,
            paragraph.retained_bytes()
        );
        if text.is_ascii() {
            let sample = font.layout_line(
                "                                                                ",
                16.0,
            );
            let scalar = font.metrics(' ', 16.0).advance_width;
            assert_eq!(sample.width, scalar * 64.0);
            continue;
        }
        let line = font.layout_line(&text, 16.0);
        let bytes = line.glyphs.capacity()
            * std::mem::size_of::<seeddesk_ui::text_layout::PositionedGlyph>()
            + line.clusters.capacity() * std::mem::size_of::<seeddesk_ui::text_layout::Cluster>()
            + line.carets.capacity() * std::mem::size_of::<seeddesk_ui::text_layout::CaretStop>();
        let mut shapes = std::collections::HashSet::new();
        for glyph in &line.glyphs {
            shapes.insert((
                glyph.face,
                glyph.glyph,
                glyph.x.to_bits(),
                glyph.y.to_bits(),
                glyph.advance.to_bits(),
            ));
        }
        println!(
            "line glyphs={} clusters={} carets={} capacity_bytes={} distinct_positions={} width={}",
            line.glyphs.len(),
            line.clusters.len(),
            line.carets.len(),
            bytes,
            shapes.len(),
            line.width
        );
        let (mut min_x, mut max_x, mut min_y, mut max_y) = (
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
        );
        for glyph in &line.glyphs {
            min_x = min_x.min(glyph.x);
            max_x = max_x.max(glyph.x);
            min_y = min_y.min(glyph.y);
            max_y = max_y.max(glyph.y);
        }
        println!("glyph origin x={min_x}..{max_x} y={min_y}..{max_y}");
        for scale in [1.0, 1.25, 2.0] {
            let mut placements = std::collections::HashSet::new();
            let mut metrics = std::collections::HashMap::new();
            let (mut left, mut right, mut top, mut bottom) =
                (i64::MAX, i64::MIN, i64::MAX, i64::MIN);
            let mut intersecting = 0;
            for glyph in &line.glyphs {
                let m = metrics
                    .entry((glyph.face, glyph.glyph))
                    .or_insert_with(|| font.indexed_metrics(glyph.face, glyph.glyph, 16.0 * scale));
                let x = (glyph.x * scale).round() as i64 + i64::from(m.xmin);
                let y = (glyph.y * scale).round() as i64 - m.height as i64 - i64::from(m.ymin);
                placements.insert((glyph.face, glyph.glyph, x, y));
                left = left.min(x);
                right = right.max(x + m.width as i64);
                top = top.min(y);
                bottom = bottom.max(y + m.height as i64);
                // A 1000x32 logical composer row, relative to its baseline.
                if x < (1000.0 * scale) as i64
                    && x + m.width as i64 > 0
                    && y < (8.0 * scale) as i64
                    && y + m.height as i64 > (-24.0 * scale) as i64
                {
                    intersecting += 1;
                }
            }
            println!("scale={scale} outline_bounds={left},{top}..{right},{bottom} distinct_device_placements={} viewport_glyphs={intersecting}", placements.len());
        }
        let mut builder = glyph_bounds::Builder::new(line.clone());
        let mut admitted = 0;
        let mut metrics_cache = std::collections::HashMap::new();
        loop {
            admitted += 1;
            let more = builder
                .advance(4096, |face, glyph| {
                    *metrics_cache
                        .entry((face, glyph))
                        .or_insert_with(|| outline_bounds(font.indexed_metrics(face, glyph, 16.0)))
                })
                .unwrap();
            if !more {
                break;
            }
        }
        let index = builder.finish().unwrap();
        let view = indexed_visible(
            &index,
            Area {
                x: 0,
                y: -24,
                width: 1000,
                height: 32,
            },
            2.0,
        );
        println!(
            "index retained={} permits={admitted} visible={} full={}",
            index.retained_bytes(),
            view.glyphs.len(),
            line.glyphs.len()
        );
        assert_eq!(admitted, line.glyphs.len().div_ceil(4096));
        assert!(line.width.is_finite());
    }
}

#[test]
fn international_glyph_y_offsets_match_indexed_masks_and_gpu_positions_at_physical_scale() {
    seeddesk_test_seal::seal_test!();
    let font = crate::test_support::test_font();
    let text = format!("a{} العربية e\u{327}\u{301}", "\u{301}".repeat(16));
    let line = font.layout_line(&text, 24.0);
    assert!(line.glyphs.iter().any(|glyph| glyph.y != 0.0));
    for scale in [1.0, 1.25, 2.0] {
        let mut expected = vec![0; 640 * 512 * 4];
        let mut actual = expected.clone();
        let (left, baseline, color) = (20, 128, Color(213, 191, 177));
        let mut reference = Canvas::over(&mut expected, 640, 512, scale);
        reference.ink = Some(Ink::Text);
        let mut tops = Vec::new();
        for glyph in &line.glyphs {
            let (metrics, mask) = font.rasterize_indexed(glyph.face, glyph.glyph, 24.0 * scale);
            if metrics.width == 0 || metrics.height == 0 {
                continue;
            }
            let x = (left as f32 * scale + glyph.x * scale).round() as i32 + metrics.xmin;
            let y = (baseline as f32 * scale).round() as i32 + (glyph.y * scale).round() as i32
                - metrics.height as i32
                - metrics.ymin;
            tops.push((x, y));
            for row in 0..metrics.height {
                for column in 0..metrics.width {
                    blend_pixel(
                        &mut reference,
                        x + column as i32,
                        y + row as i32,
                        color,
                        mask[row * metrics.width + column],
                    );
                }
            }
        }
        let mut canvas = Canvas::over(&mut actual, 640, 512, scale);
        draw_layout(
            &mut canvas,
            &font,
            left,
            baseline,
            &line,
            0..line.source_len,
            24.0,
            color,
            Default::default(),
            0,
            512,
        );
        assert!(
            actual == expected,
            "screen-down mark offsets at scale{scale}; first differing byte {:?}",
            actual.iter().zip(&expected).position(|(a, b)| a != b)
        );
        let mut scene = gpu_scene::Scene::default();
        let mut gpu = Canvas::gpu(640, 512, scale, &mut scene);
        draw_layout(
            &mut gpu,
            &font,
            left,
            baseline,
            &line,
            0..line.source_len,
            24.0,
            color,
            Default::default(),
            0,
            512,
        );
        let placed: Vec<_> = scene
            .commands
            .iter()
            .filter_map(|command| match command {
                gpu_scene::Command::Draw(q) if q.image.is_some() => Some((q.rect.left, q.rect.top)),
                _ => None,
            })
            .collect();
        assert_eq!(placed, tops, "GPU uses the same indexed mask origins");
        let mut builder = glyph_bounds::Builder::new(line.clone());
        while builder
            .advance(2, |face, glyph| {
                outline_bounds(font.indexed_metrics(face, glyph, 24.0))
            })
            .unwrap()
        {}
        let index = builder.finish().unwrap();
        let viewport = Area {
            x: 0,
            y: -24,
            width: 160,
            height: 32,
        };
        let view = indexed_visible(&index, viewport, 2.0 / scale);
        assert_eq!(
            *view,
            *indexed_visible(&index, viewport, 2.0 / scale),
            "query geometry is deterministic"
        );
        let mut full = vec![0; 640 * 512 * 4];
        let mut clipped = full.clone();
        let area = Area {
            x: left,
            y: baseline - 24,
            width: 160,
            height: 32,
        };
        Canvas::over(&mut full, 640, 512, scale).clipped(area, |canvas| {
            draw_layout(
                canvas,
                &font,
                left,
                baseline,
                &line,
                0..line.source_len,
                24.0,
                color,
                Default::default(),
                0,
                512,
            )
        });
        Canvas::over(&mut clipped, 640, 512, scale).clipped(area, |canvas| {
            draw_layout(
                canvas,
                &font,
                left,
                baseline,
                &view,
                0..view.source_len,
                24.0,
                color,
                Default::default(),
                0,
                512,
            )
        });
        assert_eq!(
            clipped, full,
            "indexed viewport preserves exact captured pixels"
        );
    }
}

#[test]
fn international_horizontal_viewport_queries_yield_without_replacing_full_geometry() {
    seeddesk_test_seal::seal_test!();
    let font = crate::test_support::test_font();
    let source = "漢".repeat(10_000);
    let line = font.layout_line(&source, 16.0);
    let mut builder = glyph_bounds::Builder::new(line.clone());
    while builder
        .advance(4096, |face, glyph| {
            outline_bounds(font.indexed_metrics(face, glyph, 16.0))
        })
        .unwrap()
    {}
    let index = builder.finish().unwrap();
    let mut query = index.query(
        glyph_bounds::Rect {
            left: line.width / 2.0,
            top: -24.0,
            width: 160.0,
            height: 32.0,
        },
        2.0,
    );
    loop {
        let before = query.examined();
        let more = query.advance(4096).unwrap();
        assert!(query.examined() - before <= 4096);
        if !more {
            break;
        }
    }
    assert!(
        query.examined() > 4096,
        "a changed horizontal viewport spans several explicit permits"
    );
    let indices = query.finish().unwrap();
    assert!(indices.len() < 64);
    assert!(
        indices.windows(2).all(|pair| pair[0] < pair[1]),
        "original paint order"
    );
    assert_eq!(line.source_len, source.len());
    assert_eq!(
        line.clusters.len(),
        10_000,
        "full geometry remains untouched"
    );
}

/// Verifies restep_thinking matches a full frame draw (preserving surrounding draws and moved
/// origins) and refuses scenes with multiple indicators (e.g., side-by-side panes) unchanged.
#[test]
fn a_thinking_step_drawn_into_a_kept_scene_is_the_whole_frame_at_that_step() {
    let accent = Color(40, 120, 220);
    let surface = Color(30, 30, 36);
    let frame = |step: u64, indicators: i32| {
        let mut scene = gpu_scene::Scene::default();
        {
            let mut canvas = Canvas::gpu(640, 512, 2.0, &mut scene);
            fill_rect(&mut canvas, 0, 0, 320, 256, surface);
            canvas.translated(20, |canvas| {
                for at in 0..indicators {
                    draw_thinking_indicator(canvas, 12, 30 + at * 40, accent, step, 10, 150);
                }
            });
            fill_rect(&mut canvas, 0, 240, 320, 16, accent);
        }
        scene
    };
    let commands = |scene: &gpu_scene::Scene| format!("{:?}", scene.commands);
    let mut kept = frame(3, 1);
    assert_eq!(kept.thinking.len(), 1);
    assert_ne!(
        commands(&frame(3, 1)),
        commands(&frame(17, 1)),
        "the dots move"
    );
    assert!(kept.restep_thinking(640, 512, 2.0, 17));
    assert_eq!(commands(&kept), commands(&frame(17, 1)));

    let mut panes = frame(3, 2);
    let before = commands(&panes);
    assert!(!panes.restep_thinking(640, 512, 2.0, 17));
    assert_eq!(commands(&panes), before);
}
