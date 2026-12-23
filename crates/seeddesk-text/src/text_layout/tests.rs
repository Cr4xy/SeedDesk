use super::*;
use skrifa::MetadataProvider;
fn layout(text: &str) -> LineLayout {
    let mut faces =
        vec![
            FontFace::from_bytes(FaceId(1), include_bytes!("../../fonts/DejaVuSans.ttf"), 0)
                .unwrap(),
        ];
    faces.extend(fonts::fallbacks());
    shape_line(text, &faces, 24.0, Direction::Auto, None)
}
#[test]
fn arabic_joins_and_retains_original_ligature_ranges() {
    let text = "سلام";
    let line = layout(text);
    assert!(line.glyphs.len() < text.chars().count());
    assert!(line
        .glyphs
        .iter()
        .all(|g| g.glyph != 0 && text.get(g.source.clone()).is_some()));
    let isolated: Vec<_> = text
        .chars()
        .flat_map(|c| layout(&c.to_string()).glyphs)
        .map(|g| g.glyph)
        .collect();
    assert!(line.glyphs.iter().any(|g| !isolated.contains(&g.glyph)));
    assert_eq!(line.clusters.len(), text.chars().count());
    assert!(line.clusters.iter().all(|c| c.level % 2 == 1));
}

#[test]
fn single_line_keeps_logical_paragraph_order_and_absolute_source_ranges() {
    let faces = [
        FontFace::from_bytes(FaceId(1), include_bytes!("../../fonts/DejaVuSans.ttf"), 0).unwrap(),
    ];
    for direction in [
        Direction::Auto,
        Direction::LeftToRight,
        Direction::RightToLeft,
    ] {
        for separator in ["\n", "\r\n", "\u{2029}"] {
            let first_source = format!("אב{separator}");
            let source = format!("{first_source}גד");
            let first = shape_line(&first_source, &faces, 24.0, direction, None);
            let second = shape_line("גד", &faces, 24.0, direction, None);
            let actual = shape_line(&source, &faces, 24.0, direction, None);
            let mut expected_glyphs = first.glyphs.clone();
            expected_glyphs.extend(second.glyphs.iter().cloned().map(|mut glyph| {
                glyph.source.start += first_source.len();
                glyph.source.end += first_source.len();
                glyph.x += first.width;
                glyph
            }));
            assert_eq!(
                actual.glyphs, expected_glyphs,
                "{direction:?} {separator:?}"
            );
            assert_eq!(actual.width, first.width + second.width);
            assert_eq!(actual.source_len, source.len());
            assert!(actual.clusters.iter().all(|cluster| {
                source.get(cluster.source.clone()).is_some()
                    && (cluster.source.end <= first_source.len()
                        || cluster.source.start >= first_source.len())
            }));
        }
    }
}
#[test]
fn mixed_hebrew_latin_digits_preserves_two_transition_positions_and_disjoint_selection() {
    let text = "abc אבג 123 xyz";
    let line = layout(text);
    let a = line
        .clusters
        .iter()
        .find(|c| &text[c.source.clone()] == "א")
        .unwrap();
    let g = line
        .clusters
        .iter()
        .find(|c| &text[c.source.clone()] == "ג")
        .unwrap();
    assert!(a.x > g.x);
    let one = line
        .clusters
        .iter()
        .find(|c| &text[c.source.clone()] == "1")
        .unwrap();
    let three = line
        .clusters
        .iter()
        .find(|c| &text[c.source.clone()] == "3")
        .unwrap();
    assert!(one.x < three.x);
    let boundary = "abc ".len();
    let leading = line
        .caret_x(Caret {
            byte: boundary,
            affinity: Affinity::Leading,
        })
        .unwrap();
    let trailing = line
        .caret_x(Caret {
            byte: boundary,
            affinity: Affinity::Trailing,
        })
        .unwrap();
    assert_ne!(leading, trailing);
    let selected = 0.."abc א".len();
    assert_eq!(&text[selected.clone()], "abc א");
    let rects = line.selection_rectangles(selected);
    assert_eq!(rects.len(), 2, "{rects:?}");
    assert!(rects[0].x + rects[0].width < rects[1].x);
}
#[test]
fn combining_and_zwj_sequences_are_indivisible_and_never_normalized() {
    for text in [
        "e\u{301}",
        "👩\u{200d}💻",
        "👨\u{200d}👩\u{200d}👧\u{200d}👦",
    ] {
        assert_eq!(grapheme_boundaries(text), [0, text.len()]);
        let line = layout(text);
        assert_eq!(line.clusters.len(), 1, "{text}");
        assert!(line
            .carets
            .iter()
            .all(|s| s.caret.byte == 0 || s.caret.byte == text.len()));
        assert!(line
            .glyphs
            .iter()
            .all(|g| g.source == (0..text.len()) && g.glyph != 0));
        if text.contains('\u{200d}') {
            assert_eq!(line.glyphs.len(), 1);
            assert_eq!(line.glyphs[0].face, fonts::EMOJI);
        }
    }
    let source = "e\u{301}x";
    assert_eq!(previous_grapheme_boundary(source, 3), 0);
    assert_eq!(next_grapheme_boundary(source, 0), 3);
    assert_eq!(floor_grapheme_boundary(source, 2), 0);
    assert_eq!(ceil_grapheme_boundary(source, 2), 3);
    assert_eq!(&source[..next_grapheme_boundary(source, 0)], "e\u{301}");
}
#[test]
fn devanagari_and_cjk_use_real_fallback_glyphs() {
    let indic = "क्षि";
    let line = layout(indic);
    assert!(line
        .glyphs
        .iter()
        .all(|g| g.face == fonts::DEVANAGARI && g.glyph != 0));
    assert!(line.glyphs.len() < indic.chars().count());
    assert_eq!(line.clusters.len(), 1);
    let cjk = "中文かな한글";
    let line = layout(cjk);
    assert_eq!(line.clusters.len(), cjk.chars().count());
    assert!(line
        .glyphs
        .iter()
        .all(|g| g.face == fonts::CJK && g.glyph != 0));
}
#[test]
fn caret_hit_test_and_visual_motion_share_the_glyph_extents() {
    for text in [
        "office",
        "مرحبا abc 123",
        "abc אבג xyz",
        "e\u{301}क्षि 👩\u{200d}💻",
    ] {
        let line = layout(text);
        for stop in &line.carets {
            let hit = line.hit_test(stop.x);
            assert!((line.caret_x(hit).unwrap() - stop.x).abs() < 0.001);
            assert!(grapheme_boundaries(text).contains(&hit.byte));
        }
        assert!(line.carets.windows(2).all(|p| p[0].x <= p[1].x));
        for p in line.carets.windows(2) {
            assert_eq!(line.visual_move(p[0].caret, true), p[1].caret);
        }
    }
}
#[test]
fn invalid_sizes_ranges_and_missing_faces_do_not_panic() {
    for size in [f32::NAN, f32::INFINITY, -1.0, 0.0] {
        assert!(shape_line("x", &[], size, Direction::Auto, None)
            .glyphs
            .is_empty());
    }
    let line = layout("abc");
    assert!(line
        .selection_rectangles(std::ops::Range { start: 2, end: 1 })
        .is_empty());
    assert!(line.selection_rectangles(0..99).is_empty());
    assert!(line.hit_test(f32::NAN).byte <= 3);
    let empty = shape_line("ü", &[], 12.0, Direction::Auto, None);
    assert_eq!(empty.clusters[0].source, 0..2);
}
#[test]
fn indexed_outlines_produce_repeatable_masks_without_face_expansion() {
    for text in ["س", "א", "e\u{301}", "क्षि", "中", "👩\u{200d}💻"] {
        let line = layout(text);
        let g = &line.glyphs[0];
        let own = FontFace::from_bytes(FaceId(1), include_bytes!("../../fonts/DejaVuSans.ttf"), 0)
            .unwrap();
        let face = fonts::face(g.face).unwrap_or(&own);
        let first = raster::rasterize(face, g.glyph, 24.0).unwrap();
        assert_eq!(first, raster::rasterize(face, g.glyph, 24.0).unwrap());
        assert!(first.mask.iter().any(|a| *a > 0), "{text}");
        assert!(first.mask.len() <= raster::MAX_MASK_BYTES);
        assert!(raster::rasterize(face, g.glyph, f32::MAX).is_none());
    }
}

/// A fixed-cell painter's scaled mask is the ordinary mask at the natural
/// scale, and a narrowed one keeps its baseline and height while it takes
/// fewer columns, for a TrueType outline and a CFF one alike.
#[test]
fn scaled_masks_match_natural_masks_and_narrow_into_their_cells() {
    let mono = FontFace::from_bytes(
        FaceId(1),
        include_bytes!("../../fonts/DejaVuSansMono.ttf"),
        0,
    )
    .unwrap();
    let cff = fonts::face(fonts::CJK).expect("the CJK face, whose outlines are CFF");
    for (face, character) in [(&mono, 'g'), (&mono, '@'), (cff, '中')] {
        let glyph = face.glyph_index(character).unwrap();
        let natural = raster::rasterize(face, glyph, 24.0).unwrap();
        let scale = raster::Scale {
            x: 24.0,
            y: 24.0,
            offset: 0.0,
        };
        let scaled = raster::rasterize_scaled(face, glyph, scale).unwrap();
        assert_eq!(
            (scaled.left, scaled.top, scaled.width, scaled.height),
            (natural.left, natural.top, natural.width, natural.height),
            "{character}"
        );
        assert!(
            (scaled.advance - natural.advance).abs() < 1e-3,
            "{character}"
        );
        let differs = scaled
            .mask
            .iter()
            .zip(&natural.mask)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        // skrifa quantizes TrueType points to 1/64 px; the scaled path scales font units directly.
        assert!(differs <= 255 / 64, "{character} differs by {differs}");
        let extents = raster::extents(face, glyph).unwrap();
        let (left, top, right, bottom) = scale.pixel_box(&extents, face.units_per_em());
        assert_eq!(
            (
                left as i32,
                top as i32,
                (right - left) as i32,
                (bottom - top) as i32
            ),
            (scaled.left, scaled.top, scaled.width, scaled.height)
        );

        let narrowed = raster::rasterize_scaled(
            face,
            glyph,
            raster::Scale {
                x: 12.0,
                offset: 3.0,
                ..scale
            },
        )
        .unwrap();
        assert!(narrowed.width < natural.width, "{character}");
        assert_eq!(
            (narrowed.top, narrowed.height),
            (natural.top, natural.height),
            "{character}"
        );
        assert!((narrowed.advance - natural.advance / 2.0).abs() < 1e-3);
        assert!(narrowed.mask.iter().any(|a| *a > 0), "{character}");
        assert!(narrowed.color.is_none());
    }
    let space = mono.glyph_index(' ').unwrap();
    let blank = raster::rasterize_scaled(
        &mono,
        space,
        raster::Scale {
            x: 20.0,
            y: 20.0,
            offset: 0.0,
        },
    )
    .unwrap();
    assert!(blank.mask.is_empty() && blank.advance > 0.0);
    for x in [0.0, -1.0, f32::NAN, raster::MAX_RASTER_SIZE * 2.0] {
        let scale = raster::Scale {
            x,
            y: 20.0,
            offset: 0.0,
        };
        assert!(raster::rasterize_scaled(&mono, space, scale).is_none());
    }
}

#[test]
fn long_lines_visit_indexed_boundary_ranges_instead_of_rescanning_the_line() {
    let source = "a".repeat(16384);
    super::shaping::take_boundary_probes();
    let line = layout(&source);
    let probes = super::shaping::take_boundary_probes();
    assert_eq!(line.clusters.len(), source.len());
    assert!(
        probes < source.len() * 40,
        "{probes} boundary comparisons for {} graphemes",
        source.len()
    );
    assert!(probes > source.len());
    let source = "aא".repeat(4096);
    super::shaping::take_boundary_probes();
    let line = shape_line(&source, &[], 12.0, Direction::Auto, None);
    let probes = super::shaping::take_boundary_probes();
    assert_eq!(line.clusters.len(), 8192);
    assert!(probes < 8192 * 40);
}

#[test]
fn extreme_finite_size_never_returns_nonfinite_geometry() {
    let face =
        FontFace::from_bytes(FaceId(1), include_bytes!("../../fonts/DejaVuSans.ttf"), 0).unwrap();
    let line = shape_line("Overflow W W W", &[face], f32::MAX, Direction::Auto, None);
    assert!(line.glyphs.is_empty());
    assert!(line.width.is_finite() && line.ascent.is_finite() && line.descent.is_finite());
    assert!(line.carets.iter().all(|c| c.x.is_finite()));
}
#[test]
fn incremental_cursor_handles_a_long_combining_cluster_and_sequence_context() {
    use unicode_segmentation::UnicodeSegmentation;
    for source in [
        format!("e{}x", "\u{301}".repeat(16384)),
        "👩\u{200d}💻x".to_owned(),
        "🇩🇪🇫🇷x".to_owned(),
        "क्षिx".to_owned(),
    ] {
        let expected: Vec<_> = source
            .grapheme_indices(true)
            .map(|(i, _)| i)
            .filter(|i| *i > 0)
            .collect();
        let mut cursor = IncrementalGrapheme::new();
        let mut buffer = String::new();
        let mut found = Vec::new();
        for c in source.chars() {
            buffer.push(c);
            if let Some(i) = cursor.boundary(&buffer) {
                found.push(i);
            }
        }
        assert_eq!(found, expected);
    }
}

#[test]
fn shared_prefix_and_wrap_helpers_bound_measurement_work_and_keep_source_bytes() {
    use unicode_segmentation::UnicodeSegmentation;
    let source = "e\u{301}👩\u{200d}💻क्षि中文".repeat(100);
    let mut calls = 0;
    let end = fitting_prefix(&source, 35.0, |part| {
        calls += 1;
        part.graphemes(true).count() as f32
    });
    assert_eq!(source[..end].graphemes(true).count(), 35);
    assert!(calls <= 16);
    assert!(grapheme_boundaries(&source).contains(&end));
    let chunks = wrap_ranges(&source, 35.0, |part| part.graphemes(true).count() as f32);
    assert_eq!(
        chunks
            .iter()
            .map(|r| &source[r.clone()])
            .collect::<String>(),
        source
    );
    assert!(chunks
        .iter()
        .all(|r| source[r.clone()].graphemes(true).count() <= 35));
    let blank = "one\n\nend\n";
    assert_eq!(
        wrap_ranges(blank, 100.0, |s| s.len() as f32),
        [0..3, 4..4, 5..8, 9..9]
    );
}

#[test]
fn nearby_ascii_movement_cost_does_not_depend_on_the_document_prefix() {
    fn measured(len: usize) -> usize {
        let source = "a".repeat(len);
        take_cursor_bytes();
        let mut at = source.len();
        for _ in 0..1000 {
            at = previous_grapheme_boundary(&source, at);
            assert_eq!(next_grapheme_boundary(&source, at), at + 1);
            assert_eq!(floor_grapheme_boundary(&source, at), at);
            assert_eq!(ceil_grapheme_boundary(&source, at), at);
        }
        take_cursor_bytes()
    }
    let short = measured(4096);
    let long = measured(4_000_000);
    assert_eq!(short, long);
    assert!(long <= 1000 * 64);
}
#[test]
fn cursor_movement_matches_unicode_segmentation_for_context_and_stale_offsets() {
    for source in [
        "e\u{301}क्षि👩\u{200d}💻🇩🇪🇫🇷z".to_owned(),
        format!("👩{}\u{200d}💻x", "\u{301}".repeat(100)),
        "🇩🇪".repeat(40),
    ] {
        let bounds = grapheme_boundaries(&source);
        for byte in 0..=source.len() + 2 {
            let floor = *bounds.iter().take_while(|b| **b <= byte).last().unwrap();
            let ceil = bounds
                .iter()
                .copied()
                .find(|b| *b >= byte)
                .unwrap_or(source.len());
            let prev = bounds
                .iter()
                .copied()
                .take_while(|b| *b < byte.min(source.len()))
                .last()
                .unwrap_or(0);
            let next = bounds
                .iter()
                .copied()
                .find(|b| *b > byte)
                .unwrap_or(source.len());
            assert_eq!(
                floor_grapheme_boundary(&source, byte),
                floor,
                "floor {byte}"
            );
            assert_eq!(ceil_grapheme_boundary(&source, byte), ceil, "ceil {byte}");
            assert_eq!(
                previous_grapheme_boundary(&source, byte),
                prev,
                "previous {byte}"
            );
            assert_eq!(next_grapheme_boundary(&source, byte), next, "next {byte}");
        }
    }
}

#[test]
fn adopted_surface_corpus_has_covered_grapheme_source_ranges() {
    let source = "ffi e\u{301} مرحبا नमस्ते 中文 👩\u{200d}🚀";
    let line = layout(source);
    let bounds = grapheme_boundaries(source);
    for g in &line.glyphs {
        assert!(
            g.glyph != 0 && bounds.contains(&g.source.start) && bounds.contains(&g.source.end),
            "glyph {g:?} source {:?}",
            &source[g.source.clone()]
        );
    }
    for c in &line.clusters {
        assert!(
            bounds.contains(&c.source.start) && bounds.contains(&c.source.end),
            "cluster {c:?}"
        );
    }
}
#[test]
fn owned_face_views_reuse_one_metadata_cache_and_indexed_metrics() {
    let owned = OwnedFace::new(
        std::sync::Arc::from(&include_bytes!("../../fonts/DejaVuSans.ttf")[..]),
        0,
    )
    .unwrap();
    super::shaping::take_metadata_builds();
    for _ in 0..32 {
        let face = owned.face().unwrap();
        assert_eq!(face.id, owned.id());
        let glyph = face.glyph_index('A').unwrap();
        let metrics = face.glyph_metrics(glyph, 24.0).unwrap();
        let mask = raster::rasterize(&face, glyph, 24.0).unwrap();
        assert_eq!(
            (metrics.left, metrics.top, metrics.width, metrics.height),
            (mask.left, mask.top, mask.width, mask.height)
        );
        assert!(face.line_metrics(24.0).unwrap().descent < 0.0);
        assert_eq!(
            shape_line("ffi العربية", &[face], 24.0, Direction::Auto, None).source_len,
            "ffi العربية".len()
        );
    }
    assert_eq!(super::shaping::take_metadata_builds(), 1);
}
#[test]
fn paragraph_rows_retain_embedding_isolate_levels_and_original_bytes() {
    use unicode_bidi::{BidiInfo, Level};
    for source in [
        "אבג abc 123 def",
        "a \u{202b}one אבג two 123\u{202c} z",
        "a \u{2067}abc אבג 123 def\u{2069} z",
        "مرحبا abc 123 xyz",
        "e\u{301} नमस्ते 中文 👩\u{200d}🚀",
    ] {
        let paragraph = Paragraph::new(std::sync::Arc::from(source), Direction::Auto);
        let info = BidiInfo::new(source, None);
        let original = &info.paragraphs[0];
        let bounds = paragraph.grapheme_boundaries();
        for parts in bounds.windows(4) {
            let range = parts[0]..parts[3];
            let row = paragraph
                .shape_range(range.clone(), &[], 24.0, None)
                .unwrap();
            let levels = info.reordered_levels(original, range.clone());
            assert_eq!(row.source_len, source.len());
            for c in &row.clusters {
                assert!(range.start <= c.source.start && c.source.end <= range.end);
                assert_eq!(c.level, levels[c.source.start].number());
            }
            for stop in &row.carets {
                assert!(bounds.contains(&stop.caret.byte));
            }
        }
        assert!(paragraph
            .shape_range(1..usize::MAX, &[], 24.0, None)
            .is_none());
        assert_eq!(
            paragraph
                .shape_range(source.len()..source.len(), &[], 24.0, None)
                .unwrap()
                .carets[0]
                .caret
                .byte,
            source.len()
        );
        let forced = Paragraph::new(std::sync::Arc::from(source), Direction::RightToLeft);
        let row = forced
            .shape_range(0..source.len(), &[], 24.0, None)
            .unwrap();
        let info = BidiInfo::new(source, Some(Level::rtl()));
        let levels = info.reordered_levels(&info.paragraphs[0], 0..source.len());
        assert!(row
            .clusters
            .iter()
            .all(|c| c.level == levels[c.source.start].number()));
    }
    let paragraph = Paragraph::new(std::sync::Arc::from("one\ntwo"), Direction::Auto);
    assert!(paragraph.shape_range(0..7, &[], 24.0, None).is_none());
}
#[test]
fn row_level_copy_work_depends_on_row_not_paragraph_length() {
    fn work(len: usize) -> usize {
        let paragraph = Paragraph::new(
            std::sync::Arc::from(format!("{}אבג xyz", "a".repeat(len))),
            Direction::Auto,
        );
        super::shaping::take_row_bytes();
        paragraph
            .shape_range(len..paragraph.text().len(), &[], 24.0, None)
            .unwrap();
        super::shaping::take_row_bytes()
    }
    assert_eq!(work(4096), work(65536));
}
#[test]
fn gdef_coordinate_carets_override_equal_ligature_subdivision() {
    fn u16_at(b: &[u8], at: usize) -> u16 {
        u16::from_be_bytes(b[at..at + 2].try_into().unwrap())
    }
    fn u32_at(b: &[u8], at: usize) -> usize {
        u32::from_be_bytes(b[at..at + 4].try_into().unwrap()) as usize
    }
    let mut bytes = include_bytes!("../../fonts/DejaVuSans.ttf").to_vec();
    let face = FontFace::from_bytes(FaceId(1), &bytes, 0).unwrap();
    let original = shape_line(
        "ffi",
        std::slice::from_ref(&face),
        24.0,
        Direction::Auto,
        None,
    );
    assert_eq!(original.glyphs.len(), 1);
    let glyph = original.glyphs[0].glyph;
    let advance = face
        .face
        .glyph_metrics(
            skrifa::instance::Size::unscaled(),
            skrifa::instance::LocationRef::default(),
        )
        .advance_width(skrifa::GlyphId::new(u32::from(glyph)))
        .unwrap();
    let first = (advance / 4.0).round() as u16;
    let second = (advance * 0.75).round() as u16;
    let record = (0..usize::from(u16_at(&bytes, 4)))
        .map(|i| 12 + i * 16)
        .find(|at| &bytes[*at..*at + 4] == b"GDEF")
        .unwrap();
    let start = u32_at(&bytes, record + 8);
    let len = u32_at(&bytes, record + 12);
    let mut table = bytes[start..start + len].to_vec();
    let offset = u16::try_from(table.len()).unwrap();
    table[8..10].copy_from_slice(&offset.to_be_bytes());
    for value in [20, 1, 6, 2, 6, 10, 1, first, 1, second, 1, 1, glyph] {
        table.extend_from_slice(&value.to_be_bytes());
    }
    while !bytes.len().is_multiple_of(4) {
        bytes.push(0);
    }
    let new_start = u32::try_from(bytes.len()).unwrap();
    bytes[record + 8..record + 12].copy_from_slice(&new_start.to_be_bytes());
    bytes[record + 12..record + 16]
        .copy_from_slice(&u32::try_from(table.len()).unwrap().to_be_bytes());
    bytes.extend_from_slice(&table);
    let changed = FontFace::from_bytes(FaceId(2), &bytes, 0).unwrap();
    let line = shape_line("ffi", &[changed], 24.0, Direction::Auto, None);
    for (byte, units) in [(1, first), (2, second)] {
        let x = line
            .caret_x(Caret {
                byte,
                affinity: Affinity::Leading,
            })
            .unwrap();
        assert!(
            (x - units as f32 * 24.0 / 2048.0).abs() < 0.001,
            "{byte}: {x}"
        );
    }
}

#[test]
fn paragraph_wrapping_callback_keeps_context_spaces_and_absolute_offsets() {
    let source = "start \u{2067}abc אבג 123 xyz\u{2069} end e\u{301}";
    let paragraph = Paragraph::new(std::sync::Arc::from(source), Direction::Auto);
    let face =
        FontFace::from_bytes(FaceId(1), include_bytes!("../../fonts/DejaVuSans.ttf"), 0).unwrap();
    let rows = paragraph.wrap_ranges(90.0, |range| {
        paragraph
            .shape_range(range, std::slice::from_ref(&face), 24.0, None)
            .unwrap()
            .width
    });
    assert_eq!(
        rows.iter().map(|r| &source[r.clone()]).collect::<String>(),
        source
    );
    assert!(rows.len() > 1);
    for range in rows {
        let line = paragraph
            .shape_range(range.clone(), std::slice::from_ref(&face), 24.0, None)
            .unwrap();
        assert!(line.width <= 90.0);
        assert!(line
            .clusters
            .iter()
            .all(|c| c.source.start >= range.start && c.source.end <= range.end));
    }
    let source = "word next last";
    let rows = wrap_ranges_at(source, 10.0, |r| r.len() as f32);
    assert_eq!(rows, [0..10, 10..14]);
}

#[test]
fn paragraph_wrapping_keeps_unicode_hard_breaks_out_of_shaped_rows() {
    for separator in [
        "\n", "\r", "\r\n", "\u{000b}", "\u{000c}", "\u{0085}", "\u{001c}", "\u{001d}", "\u{001e}",
        "\u{2028}", "\u{2029}",
    ] {
        let source = format!("abc{separator}אבג{separator}{separator}");
        let paragraph = Paragraph::new(std::sync::Arc::from(source.as_str()), Direction::Auto);
        let rows = paragraph.wrap_ranges(300.0, |range| {
            paragraph
                .shape_range(range, &[], 20.0, None)
                .expect("each measured row stays inside one bidi paragraph and whole graphemes")
                .width
        });
        let shown: Vec<_> = rows.iter().map(|range| &source[range.clone()]).collect();
        assert_eq!(shown, ["abc", "אבג", "", ""], "{separator:?}");
        for row in rows {
            assert!(paragraph
                .shape_range(row.clone(), &[], 20.0, None)
                .is_some());
            assert!(paragraph.grapheme_boundaries().contains(&row.start));
            assert!(paragraph.grapheme_boundaries().contains(&row.end));
        }
        assert_eq!(paragraph.text(), source);
    }
}

#[test]
fn selection_edges_use_the_selected_cluster_at_coincident_bidi_boundaries() {
    let source = "abc אבג def";
    let line = layout(source);
    // Hebrew occupies x=... in reverse logical order. Its visual right edge
    // coincides with a different Latin caret, which hit_test cannot separate.
    let end = source.find(" def").unwrap();
    let right = line.selection_edge(4..end, true).unwrap();
    assert_eq!(
        right,
        Caret {
            byte: 4,
            affinity: Affinity::Leading
        }
    );
    let left = line.selection_edge(4..end, false).unwrap();
    assert_eq!(
        left,
        Caret {
            byte: end,
            affinity: Affinity::Trailing
        }
    );
    let spans = line.selection_rectangles(2..8);
    let left = line.selection_edge(2..8, false).unwrap();
    let right = line.selection_edge(2..8, true).unwrap();
    assert!((line.caret_x(left).unwrap() - spans[0].x).abs() < 0.001);
    let last = spans.last().unwrap();
    assert!((line.caret_x(right).unwrap() - last.x - last.width).abs() < 0.001);
    assert!(line.selection_edge(0..0, true).is_none());
    assert!(line
        .selection_edge(Range { start: 8, end: 2 }, false)
        .is_none());
    assert!(line.selection_edge(0..source.len() + 1, true).is_none());
    let paragraph = Paragraph::new(std::sync::Arc::from(source), Direction::Auto);
    let row = paragraph.shape_range(4..end, &[], 20.0, None).unwrap();
    assert!(row.selection_edge(0..2, true).is_none());
    assert!(row.selection_edge(4..end, true).is_some());
}

#[test]
fn paragraph_and_hard_line_ranges_preserve_crlf_and_line_separator_context() {
    let source = "a\r\nb\u{2067}אב\u{2028}גד\u{2069}\u{2029}\n";
    let paragraphs: Vec<_> = paragraph_ranges(source).collect();
    assert_eq!(
        paragraphs
            .iter()
            .map(|r| &source[r.clone()])
            .collect::<Vec<_>>(),
        ["a", "b\u{2067}אב\u{2028}גד\u{2069}", "", ""]
    );
    let lines: Vec<_> = hard_line_ranges(source).collect();
    assert_eq!(
        lines.iter().map(|r| &source[r.clone()]).collect::<Vec<_>>(),
        ["a", "b\u{2067}אב", "גד\u{2069}", "", ""]
    );
    let bounds = grapheme_boundaries(source);
    for range in paragraphs.into_iter().chain(lines) {
        assert!(bounds.contains(&range.start));
        assert!(bounds.contains(&range.end));
    }
    let empty = std::iter::once(0..0).collect::<Vec<_>>();
    assert_eq!(paragraph_ranges("").collect::<Vec<_>>(), empty);
    assert_eq!(hard_line_ranges("").collect::<Vec<_>>(), empty);
}

#[test]
fn glyph_visibility_matches_brute_force_ink_bounds_in_original_paint_order() {
    use std::sync::Arc;
    use visibility::{Builder, Rect};
    let line = Arc::new(LineLayout {
        glyphs: (0..16_384)
            .map(|i| PositionedGlyph {
                face: FaceId(1),
                glyph: i as u16,
                source: i..i + 1,
                x: ((i * 37) % 200) as f32 - 100.0,
                y: ((i * 101) % 1000) as f32 - 500.0,
                advance: 1.0,
            })
            .collect(),
        source_len: 16_384,
        ..Default::default()
    });
    let metrics = |_: FaceId, glyph: u16| Rect {
        left: -5.0,
        top: -((glyph % 13) as f32) - 4.0,
        width: (glyph % 11) as f32 + 1.0,
        height: (glyph % 13) as f32 + 3.0,
    };
    let mut builder = Builder::new(line.clone());
    assert_eq!(builder.retained_bytes(), 0);
    let mut calls = 0;
    loop {
        let before = calls;
        let more = builder
            .advance(4096, |face, glyph| {
                calls += 1;
                metrics(face, glyph)
            })
            .unwrap();
        assert!(calls - before <= 4096);
        if !more {
            break;
        }
    }
    assert_eq!(calls, line.glyphs.len());
    let built_bytes = builder.retained_bytes();
    assert!(built_bytes > 0);
    let index = builder.finish().unwrap();
    assert_eq!(index.retained_bytes(), built_bytes);
    assert!(Arc::ptr_eq(index.line(), &line));
    for margin in [0.0, 1.6, 2.0] {
        let viewport = Rect {
            left: -12.0,
            top: -70.0,
            width: 30.0,
            height: 22.0,
        };
        let expected: Vec<_> = line
            .glyphs
            .iter()
            .enumerate()
            .filter_map(|(i, glyph)| {
                let ink = metrics(glyph.face, glyph.glyph);
                let horizontal = glyph.x + ink.left..glyph.x + ink.left + ink.width;
                let vertical = glyph.y + ink.top..glyph.y + ink.top + ink.height;
                (horizontal.start < viewport.left + viewport.width + margin
                    && horizontal.end > viewport.left - margin
                    && vertical.start < viewport.top + viewport.height + margin
                    && vertical.end > viewport.top - margin)
                    .then_some(i)
            })
            .collect();
        assert!(!expected.is_empty());
        let mut query = index.query(viewport, margin);
        assert_eq!(query.retained_bytes(), 0);
        let mut examined = 0;
        loop {
            let more = query.advance(17).unwrap();
            assert!(query.examined() - examined <= 17);
            examined = query.examined();
            if !more {
                break;
            }
        }
        let query_bytes = query.retained_bytes();
        let visible = query.finish().unwrap();
        assert_eq!(
            query_bytes,
            visible.capacity() * std::mem::size_of::<usize>()
        );
        assert_eq!(visible, expected);
    }
    // Visibility metadata never replaces or rewrites the source layout.
    assert_eq!(line.glyphs.len(), 16_384);
    assert_eq!(line.glyphs.last().unwrap().source, 16_383..16_384);
}

#[test]
fn glyph_visibility_yields_on_horizontal_rows_and_bounds_vertical_queries() {
    use std::sync::Arc;
    use visibility::{Builder, Rect};
    for vertical in [false, true] {
        let line = Arc::new(LineLayout {
            glyphs: (0..16_384)
                .map(|i| PositionedGlyph {
                    face: FaceId(1),
                    glyph: 1,
                    source: i..i + 1,
                    x: if vertical { 0.0 } else { i as f32 * 20.0 },
                    y: if vertical { -(i as f32) * 20.0 } else { 0.0 },
                    advance: 1.0,
                })
                .collect(),
            ..Default::default()
        });
        let mut builder = Builder::new(line);
        assert!(builder.advance(0, |_, _| panic!("zero permit")).unwrap());
        while builder
            .advance(4096, |_, _| Rect {
                left: -2.0,
                top: -10.0,
                width: 8.0,
                height: 12.0,
            })
            .unwrap()
        {}
        let index = builder.finish().unwrap();
        let mut query = index.query(
            Rect {
                left: -5.0,
                top: -15.0,
                width: 20.0,
                height: 20.0,
            },
            0.0,
        );
        assert!(query.advance(0).unwrap());
        let mut before = 0;
        while query.advance(127).unwrap() {
            assert!(query.examined() - before <= 127);
            before = query.examined();
        }
        assert!(query.examined() - before <= 127);
        if vertical {
            assert!(query.examined() <= 2);
        } else {
            assert_eq!(query.examined(), 16_384);
        }
        assert_eq!(query.finish().unwrap(), [0]);
    }
}

#[test]
fn glyph_visibility_refuses_invalid_and_empty_ink_or_viewports() {
    use std::sync::Arc;
    use visibility::{Builder, Rect};
    let line = Arc::new(LineLayout {
        glyphs: (0..3)
            .map(|i| PositionedGlyph {
                face: FaceId(1),
                glyph: i,
                source: 0..0,
                x: 0.0,
                y: 0.0,
                advance: 0.0,
            })
            .collect(),
        ..Default::default()
    });
    assert!(Builder::new(line.clone()).finish().is_none());
    let mut builder = Builder::new(line);
    assert!(!builder
        .advance(3, |_, glyph| Rect {
            left: if glyph == 0 { f32::NAN } else { 0.0 },
            top: 0.0,
            width: if glyph == 1 { 0.0 } else { 10.0 },
            height: 10.0,
        })
        .unwrap());
    let index = builder.finish().unwrap();
    let valid = Rect {
        left: 0.0,
        top: 0.0,
        width: 10.0,
        height: 10.0,
    };
    for (viewport, margin) in [
        (
            Rect {
                width: 0.0,
                ..valid
            },
            0.0,
        ),
        (
            Rect {
                height: -1.0,
                ..valid
            },
            0.0,
        ),
        (
            Rect {
                left: f32::NAN,
                ..valid
            },
            0.0,
        ),
        (
            Rect {
                top: f32::INFINITY,
                ..valid
            },
            0.0,
        ),
        (
            Rect {
                left: f32::MAX,
                width: f32::MAX,
                ..valid
            },
            0.0,
        ),
        (
            Rect {
                top: -f32::MAX,
                ..valid
            },
            f32::MAX,
        ),
        (valid, -1.0),
    ] {
        let mut query = index.query(viewport, margin);
        assert!(!query.advance(1).unwrap());
        assert_eq!(query.examined(), 0);
        assert!(query.finish().unwrap().is_empty());
    }
    let mut query = index.query(valid, 0.0);
    assert!(!query.advance(1).unwrap());
    assert_eq!(query.finish().unwrap(), [2]);
}

#[test]
fn horizontal_glyph_visibility_matches_brute_force_and_examines_only_the_view() {
    use std::sync::Arc;
    use visibility::{Builder, Rect};
    // Paint order runs right to left in the middle third, as a reordered
    // right-to-left run does, and every 997th glyph overhangs far leftwards
    // like a wide mark: its ink reaches a view its left edge never enters.
    let count = 30_000;
    let line = Arc::new(LineLayout {
        glyphs: (0..count)
            .map(|i| {
                let slot = if (10_000..20_000).contains(&i) {
                    30_000 - i
                } else {
                    i
                };
                PositionedGlyph {
                    face: FaceId(1),
                    glyph: (i % 997) as u16,
                    source: i..i + 1,
                    x: slot as f32 * 7.0,
                    y: 0.0,
                    advance: 7.0,
                }
            })
            .collect(),
        source_len: count,
        ..Default::default()
    });
    let metrics = |_: FaceId, glyph: u16| match glyph {
        0 => Rect {
            left: -300.0,
            top: -10.0,
            width: 310.0,
            height: 12.0,
        },
        // No ink at all, as a space has, is never painted.
        5 => Rect {
            left: 0.0,
            top: 0.0,
            width: 0.0,
            height: 0.0,
        },
        _ => Rect {
            left: -1.5,
            top: -10.0,
            width: 9.0 + (glyph % 3) as f32,
            height: 12.0,
        },
    };
    let mut builder = Builder::new(line.clone());
    while builder.advance(4096, metrics).unwrap() {}
    let index = builder.finish_horizontal().unwrap();
    assert!(Arc::ptr_eq(index.line(), &line));
    assert!(index.retained_bytes() > 0);
    for (left, right) in [
        (0.0, 300.0),
        (70_000.0, 70_400.0),
        (139_950.0, 140_300.0),
        (209_900.0, 210_100.0),
        (-50.0, 1.0),
        (-1_000.0, -400.0),
    ] {
        let expected: Vec<_> = line
            .glyphs
            .iter()
            .enumerate()
            .filter_map(|(i, glyph)| {
                let ink = metrics(glyph.face, glyph.glyph);
                (ink.width > 0.0
                    && glyph.x + ink.left < right
                    && glyph.x + ink.left + ink.width > left)
                    .then_some(i)
            })
            .collect();
        let (visible, examined) = index.visible(left, right);
        assert_eq!(visible, expected, "view {left}..{right}");
        assert!(
            examined <= expected.len() + 80,
            "a narrow view examines about what it shows, not {examined} of {count}"
        );
    }
    assert_eq!(index.visible(10.0, 10.0), (Vec::new(), 0));
    assert_eq!(index.visible(f32::NAN, 10.0), (Vec::new(), 0));
    let mut unfinished = Builder::new(line);
    unfinished.advance(1, metrics).unwrap();
    assert!(unfinished.finish_horizontal().is_none());
}

#[test]
fn paragraph_direction_follows_the_first_strong_character_outside_isolates() {
    assert_eq!(paragraph_direction(""), Direction::LeftToRight);
    assert_eq!(
        paragraph_direction(&"12+3*".repeat(10_000)),
        Direction::LeftToRight
    );
    assert_eq!(paragraph_direction("12 + שלום abc"), Direction::RightToLeft);
    assert_eq!(paragraph_direction("(1) abc שלום"), Direction::LeftToRight);
    assert_eq!(paragraph_direction("٣ مرحبا"), Direction::RightToLeft);
    // An isolate's contents never decide; a paragraph separator ends the search.
    assert_eq!(
        paragraph_direction("\u{2067}abc\u{2069} שלום"),
        Direction::RightToLeft
    );
    assert_eq!(paragraph_direction("123\nשלום"), Direction::LeftToRight);
    // Only text without a strong character takes a caller's fallback.
    let rtl = Direction::RightToLeft;
    assert_eq!(paragraph_direction_or("12 + 3", rtl), rtl);
    assert_eq!(paragraph_direction_or("", rtl), rtl);
    assert_eq!(
        paragraph_direction_or("12 abc", rtl),
        Direction::LeftToRight
    );
    assert_eq!(paragraph_direction_or("123\nשלום", rtl), rtl);
    assert_eq!(
        paragraph_direction("123\u{2029}שלום"),
        Direction::LeftToRight
    );
    // The same answer the shaper's own analysis reaches.
    for text in ["12 + שלום abc", "(1) abc שלום", "٣ مرحبا", "1 2 3"] {
        let rtl = paragraph_direction(text) == Direction::RightToLeft;
        let auto = layout(text);
        let explicit = shape_line(
            text,
            &[
                FontFace::from_bytes(FaceId(1), include_bytes!("../../fonts/DejaVuSans.ttf"), 0)
                    .unwrap(),
            ]
            .into_iter()
            .chain(fonts::fallbacks())
            .collect::<Vec<_>>(),
            24.0,
            if rtl {
                Direction::RightToLeft
            } else {
                Direction::LeftToRight
            },
            None,
        );
        assert_eq!(auto, explicit, "{text}");
    }
}

#[test]
fn an_excerpt_shaped_alone_keeps_absolute_source_offsets() {
    let text = "abc אבג def ".repeat(50);
    let start = 120;
    let end = 240;
    let mut part = layout(&text[start..end]);
    let width = part.width;
    part.offset_source(start, text.len());
    assert_eq!(part.source_len, text.len());
    assert_eq!(part.width, width, "positions stay the part's own");
    assert!(part
        .glyphs
        .iter()
        .all(|g| g.source.start >= start && g.source.end <= end));
    assert!(part
        .clusters
        .iter()
        .all(|c| c.source.start >= start && c.source.end <= end));
    assert!(part
        .carets
        .iter()
        .all(|s| (start..=end).contains(&s.caret.byte)));
    let hit = part.hit_test(width / 2.0);
    assert!((start..=end).contains(&hit.byte));
    assert!(part.caret_x(hit).is_some());
    assert!(part
        .caret_x(Caret {
            byte: 0,
            ..Caret::default()
        })
        .is_none());
}

fn rebrand_ttf_ascii(bytes: &[u8], from: &str, to: &str) -> Vec<u8> {
    assert_eq!(from.len(), to.len());
    let mut out = bytes.to_vec();
    let from_ascii = from.as_bytes();
    let to_ascii = to.as_bytes();
    let from_utf16: Vec<u8> = from.bytes().flat_map(|b| [0, b]).collect();
    let to_utf16: Vec<u8> = to.bytes().flat_map(|b| [0, b]).collect();
    for i in 0..=out.len().saturating_sub(from_utf16.len()) {
        if &out[i..i + from_utf16.len()] == from_utf16.as_slice() {
            out[i..i + from_utf16.len()].copy_from_slice(&to_utf16);
        }
    }
    for i in 0..=out.len().saturating_sub(from_ascii.len()) {
        if &out[i..i + from_ascii.len()] == from_ascii {
            out[i..i + from_ascii.len()].copy_from_slice(to_ascii);
        }
    }
    out
}

fn with_custom_name_table(base_ttf: &[u8], entries: &[(u16, &str)]) -> Vec<u8> {
    let mut out = base_ttf.to_vec();
    // Pad to 4-byte boundary before appending the new OpenType `name` table.
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
    let name_offset = out.len() as u32;
    let mut sorted: Vec<(u16, &str)> = entries.to_vec();
    sorted.sort_by_key(|(id, _)| *id);
    let count = sorted.len() as u16;
    let storage_offset = 6u16 + count * 12;
    let mut table = Vec::new();
    table.extend_from_slice(&0u16.to_be_bytes()); // format 0
    table.extend_from_slice(&count.to_be_bytes());
    table.extend_from_slice(&storage_offset.to_be_bytes());
    let mut string_storage = Vec::new();
    for (name_id, text) in sorted {
        let encoded: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        let str_offset = string_storage.len() as u16;
        let str_len = encoded.len() as u16;
        string_storage.extend_from_slice(&encoded);
        table.extend_from_slice(&3u16.to_be_bytes()); // platformID: Windows
        table.extend_from_slice(&1u16.to_be_bytes()); // encodingID: Unicode BMP
        table.extend_from_slice(&0x0409u16.to_be_bytes()); // languageID: en-US
        table.extend_from_slice(&name_id.to_be_bytes());
        table.extend_from_slice(&str_len.to_be_bytes());
        table.extend_from_slice(&str_offset.to_be_bytes());
    }
    table.extend_from_slice(&string_storage);
    let name_len = table.len() as u32;
    out.extend_from_slice(&table);

    let num_tables = u16::from_be_bytes([out[4], out[5]]) as usize;
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        if &out[rec..rec + 4] == b"name" {
            out[rec + 8..rec + 12].copy_from_slice(&name_offset.to_be_bytes());
            out[rec + 12..rec + 16].copy_from_slice(&name_len.to_be_bytes());
        }
    }
    out
}

fn build_ttc(faces: &[&[u8]]) -> Vec<u8> {
    let header_len = 12 + faces.len() * 4;
    let mut out = Vec::new();
    out.extend_from_slice(b"ttcf");
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // version 1.0
    out.extend_from_slice(&(faces.len() as u32).to_be_bytes());
    let offsets_pos = out.len();
    out.resize(header_len, 0);
    for (idx, face) in faces.iter().enumerate() {
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        let base_offset = out.len() as u32;
        out[offsets_pos + idx * 4..offsets_pos + (idx + 1) * 4]
            .copy_from_slice(&base_offset.to_be_bytes());
        let mut adjusted = (*face).to_vec();
        let num_tables = u16::from_be_bytes([adjusted[4], adjusted[5]]) as usize;
        for t in 0..num_tables {
            let rec = 12 + t * 16;
            let orig = u32::from_be_bytes([
                adjusted[rec + 8],
                adjusted[rec + 9],
                adjusted[rec + 10],
                adjusted[rec + 11],
            ]);
            adjusted[rec + 8..rec + 12].copy_from_slice(&(orig + base_offset).to_be_bytes());
        }
        out.extend_from_slice(&adjusted);
    }
    out
}

#[test]
fn owned_face_supports_static_and_shared_backing_and_extracts_sanitized_family_names() {
    let orbitron = fonts::orbitron_bytes();
    let static_face = FontFace::from_bytes(fonts::identity(orbitron, 0), orbitron, 0).unwrap();
    let from_static = OwnedFace::from_static_face(&static_face);
    let from_shared = OwnedFace::new(std::sync::Arc::from(orbitron), 0).unwrap();
    assert_eq!(from_static.id(), from_shared.id());
    assert!(!fonts::is_bundle_face_id(from_static.id()));
    assert_eq!(from_static.units_per_em(), from_shared.units_per_em());
    assert_eq!(from_static.glyph_index('A'), from_shared.glyph_index('A'));
    assert!(static_face.has_charmap());

    // Built-in theme faces are refused by font_family_name so a bundled theme
    // font cannot shadow or spoof system/built-in fontconfig families.
    assert_eq!(from_static.family_name(), None);
    assert_eq!(font_family_name(fonts::space_grotesk_bytes(), 0), None);
    assert_eq!(font_family_name(fonts::cabin_bytes(), 0), None);
    assert_eq!(font_family_name(fonts::jetbrains_mono_bytes(), 0), None);

    // Custom family name parses cleanly from a rebranded TTF.
    let custom = rebrand_ttf_ascii(orbitron, "Orbitron", "CustomUI");
    let custom_face = OwnedFace::new(std::sync::Arc::from(custom.as_slice()), 0).unwrap();
    assert_eq!(custom_face.family_name().as_deref(), Some("CustomUI"));

    assert_eq!(font_family_name(b"not a font", 0), None);
    for bad in [
        "",
        "   ",
        "12345",
        "Bad,Name",
        "Bad:Name",
        "Bad;Name",
        "Bad=Name",
        "Bad/Name",
        "Bad\\Name",
        "Bad'Name",
        "Bad\"Name",
        "Bad\nName",
        "Bad\0Name",
        "Bad\tName",
        "Bad\u{00A0}Name",
        "Bad\u{034F}Name",
        "Bad\u{115F}Name",
        "Bad\u{180E}Name",
        "Bad\u{200B}Name",
        "Bad\u{202E}Name",
        "Bad\u{2066}Name",
        "Bad\u{3164}Name",
        "Bad\u{FE00}Name",
        "Bad\u{FE0F}Name",
        "Bad\u{FEFF}Name",
        "Bad\u{FFA0}Name",
        "Bad\u{E0020}Name",
        "sans-serif",
        "Sans Serif",
        "Sans_Serif",
        "\u{017F}ans",
        "SERIF",
        "\u{017F}erif",
        "Monospace",
        "Mono space",
        "Mono-Space",
        "mono\u{017F}pace",
        "\u{FB01}xed",
        "system-ui",
        "System UI",
        "\u{017F}ystem-ui",
        "DejaVu Sans",
        "Deja Vu Sans",
        "DejaVu-Sans-Mono",
        "DejaVu Serif",
        "DejaVu Sans Mono",
        "Orbitron",
        "Space Grotesk",
        "Space_Grotesk",
        "\u{017F}pace Grotesk",
        "Cabin",
        "C a b i n",
        "JetBrains Mono",
        "Jet Brains Mono",
        "JetBrain\u{017F} Mono",
        "Noto Sans",
        "NotoSans",
        "Noto_Serif",
        "Noto Color Emoji",
        &"A".repeat(129),
    ] {
        assert_eq!(sanitize_font_family_name(bad), None, "{bad:?}");
    }
    assert_eq!(
        sanitize_font_family_name("  Atelier Display  ").as_deref(),
        Some("Atelier Display")
    );

    // F2: Dual-record smuggling (ID 16 reserved + ID 1 benign, or vice versa,
    // or WWS ID 21 reserved) must refuse the ENTIRE font rather than falling
    // through to the benign record.
    let benign = with_custom_name_table(orbitron, &[(1, "Harmless UI"), (16, "Harmless UI")]);
    assert_eq!(font_family_name(&benign, 0).as_deref(), Some("Harmless UI"));

    let smuggle_id16 =
        with_custom_name_table(orbitron, &[(1, "Harmless UI"), (16, "DejaVu Sans Mono")]);
    assert_eq!(font_family_name(&smuggle_id16, 0), None);

    let smuggle_id1 = with_custom_name_table(orbitron, &[(1, "Deja Vu Sans"), (16, "Harmless UI")]);
    assert_eq!(font_family_name(&smuggle_id1, 0), None);

    let smuggle_id21 = with_custom_name_table(
        orbitron,
        &[(1, "Harmless UI"), (16, "Harmless UI"), (21, "Mono space")],
    );
    assert_eq!(font_family_name(&smuggle_id21, 0), None);

    // F2: Multi-face TTCs must inspect ALL faces; a reserved family in face 1
    // refuses the entire collection even when querying face 0.
    let benign_mono =
        with_custom_name_table(orbitron, &[(1, "Harmless Mono"), (16, "Harmless Mono")]);
    let clean_ttc = build_ttc(&[&benign, &benign_mono]);
    assert_eq!(
        font_family_name(&clean_ttc, 0).as_deref(),
        Some("Harmless UI")
    );
    assert_eq!(
        font_family_name(&clean_ttc, 1).as_deref(),
        Some("Harmless Mono")
    );

    let poisoned_face = with_custom_name_table(orbitron, &[(1, "NotoSans"), (16, "NotoSans")]);
    let poisoned_ttc = build_ttc(&[&benign, &poisoned_face]);
    assert_eq!(font_family_name(&poisoned_ttc, 0), None);
    assert_eq!(font_family_name(&poisoned_ttc, 1), None);
}
