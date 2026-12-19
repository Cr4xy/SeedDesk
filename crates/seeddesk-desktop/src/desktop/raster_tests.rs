use super::*;
use crate::desktop::scene_painter::ShellTextGeometry;
use seeddesk_ui::appearance::skin;
use seeddesk_ui::text_layout::{Affinity, Caret};

fn grid(scale_percent: u32) -> OutputGrid {
    OutputGrid {
        output: Rect {
            x: -640,
            y: 230,
            width: 800,
            height: 600,
        },
        scale_percent,
    }
}

fn pixels(elements: &[SolidSceneElement], grid: OutputGrid) -> HashMap<(i32, i32), [u8; 4]> {
    let mut result = HashMap::new();
    for element in elements {
        let device = |units: i64, origin: i32| {
            scene_device_pixel(
                units - i64::from(origin) * i64::from(SCENE_UNITS_PER_PIXEL),
                grid.scale_percent,
            ) as i32
        };
        let left = device(i64::from(element.rectangle.x), grid.output.x);
        let top = device(i64::from(element.rectangle.y), grid.output.y);
        let right = device(element.rectangle.right(), grid.output.x);
        let bottom = device(element.rectangle.bottom(), grid.output.y);
        for y in top..bottom {
            for x in left..right {
                let pixel = result.entry((x, y)).or_insert([0; 4]);
                blend_premultiplied_pixel(pixel, element.rgba);
            }
        }
    }
    result
}

fn raster_pixels(
    image: &seeddesk_core::desktop_protocol::RasterImage,
    left: i32,
    top: i32,
) -> HashMap<(i32, i32), [u8; 4]> {
    image
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, pixel)| pixel[3] != 0)
        .map(|(index, pixel)| {
            (
                (
                    left + (index % image.width as usize) as i32,
                    top + (index / image.width as usize) as i32,
                ),
                *pixel,
            )
        })
        .collect()
}

fn caret(byte: usize) -> Caret {
    Caret {
        byte,
        affinity: Affinity::Leading,
    }
}

fn clear_text_caches() {
    TEXT_WIDTHS.with(|cache| cache.borrow_mut().clear());
    TEXT_RASTERS.with(|cache| cache.borrow_mut().clear());
}

fn assert_text_caches_empty() {
    assert!(TEXT_WIDTHS.with(|cache| cache.borrow().entries.is_empty()));
    assert!(TEXT_RASTERS.with(|cache| cache.borrow().entries.is_empty()));
}

fn text_geom(
    source: &str,
    caret: Caret,
    selection: Option<std::ops::Range<usize>>,
    preedit: Option<&seeddesk_ui::composition::Preedit>,
    field: Rect,
) -> ShellTextGeometry {
    ShellTextGeometry::new(
        body_font(),
        source,
        caret,
        selection,
        preedit,
        field,
        Rect { width: 1, ..field },
    )
}

fn rename_field(search: Rect, search_text: Rect) -> DesktopRenameField {
    DesktopRenameField {
        output: 0,
        rectangle: search,
        text: search_text,
        reason: None,
    }
}

#[test]
fn shaped_images_and_coverage_runs_have_identical_pixels_on_scaled_offset_outputs() {
    seeddesk_ui::appearance::adopt(seeddesk_ui::appearance::Snapshot::default());
    let font = body_font();
    let text = "ffi e\u{301} مرحبا नमस्ते 中文 👩\u{200d}🚀";
    for scale in [100, 125, 175, 200] {
        let grid = grid(scale);
        let (x, y) = (grid.output.x + 30, grid.output.y + 30);
        let mut runs = Vec::new();
        push_text(&mut runs, grid, font, text, x, y, text_rgba());
        let actual = pixels(&runs, grid);
        let raster = text_raster(font, text, text_rgba(), grid).unwrap();
        let expected = raster_pixels(
            &raster.image,
            grid.device_x(x) + raster.left,
            grid.device_y(y) + raster.top,
        );
        assert_eq!(
            actual, expected,
            "scale {scale} preserves glyph offsets and overlap blending"
        );
    }
}

#[test]
fn an_emoji_is_drawn_in_its_own_colours_whatever_colour_the_label_is() {
    seeddesk_ui::appearance::adopt(seeddesk_ui::appearance::Snapshot::default());
    let font = body_font();
    let grid = grid(100);
    let white = text_raster(font, "😀", [255, 255, 255, 255], grid).unwrap();
    let black = text_raster(font, "😀", [0, 0, 0, 255], grid).unwrap();
    assert_eq!(white.image.pixels, black.image.pixels);
    assert!(
        white
            .image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|[red, green, blue, alpha]| *alpha == 255
                && *red > 200
                && *green > 150
                && *blue < 100),
        "the face is yellow"
    );
    // The coverage runs an edge-clipped label falls back to carry the same
    // colours, as runs of one colour each.
    let mut runs = Vec::new();
    push_text(
        &mut runs,
        grid,
        font,
        "😀",
        grid.output.x + 30,
        grid.output.y + 30,
        [0, 0, 0, 255],
    );
    let colours = runs
        .iter()
        .map(|run| run.rgba)
        .collect::<std::collections::HashSet<_>>();
    assert!(colours.len() > 3, "{colours:?}");
}

#[test]
fn shaped_text_images_do_not_alias_nearby_font_sizes() {
    TEXT_RASTERS.with(|cache| cache.borrow_mut().clear());
    let font = body_font();
    let near = ShellFont {
        size: font.size + 1.0 / 1024.0,
        ..font
    };
    let grid = grid(100);
    let source = "ffi e\u{301} مرحبا 中文";
    assert_eq!(
        (font.size * 64.0).round(),
        (near.size * 64.0).round(),
        "the former rounded cache key aliases these requests"
    );
    let first = text_raster(font, source, text_rgba(), grid).unwrap();
    let second = text_raster(near, source, text_rgba(), grid).unwrap();
    assert!(!Rc::ptr_eq(&first, &second));
    assert!(Rc::ptr_eq(
        &second,
        &text_raster(near, source, text_rgba(), grid).unwrap()
    ));
    let mut runs = Vec::new();
    push_text(
        &mut runs,
        grid,
        near,
        source,
        grid.output.x,
        grid.output.y,
        text_rgba(),
    );
    let expected = raster_pixels(&second.image, second.left, second.top);
    assert_eq!(pixels(&runs, grid), expected);
}

#[test]
fn shell_editor_geometry_retains_bidi_affinities_and_disjoint_selection() {
    let source = "abc אבג def";
    let field = Rect {
        x: -590,
        y: 260,
        width: 300,
        height: 24,
    };
    let geometry = text_geom(source, caret(4), Some(2..8), None, field);
    assert_eq!(geometry.selection.len(), 2);
    assert!(geometry.selection[0].right() < geometry.selection[1].x);
    let stops: Vec<_> = geometry
        .line
        .carets
        .iter()
        .filter(|stop| stop.caret.byte == 4)
        .collect();
    assert_eq!(stops.len(), 2);
    assert_ne!(stops[0].x, stops[1].x);
    for stop in stops {
        let geometry = text_geom(source, stop.caret, None, None, field);
        assert_eq!(geometry.caret.unwrap().x, field.x + stop.x.round() as i32);
        let hit = geometry.hit_test(f64::from(field.x) + f64::from(stop.x));
        assert!((geometry.line.caret_x(hit).unwrap() - stop.x).abs() < 0.001);
    }
}

#[test]
fn narrow_shell_editor_clips_full_shaping_and_keeps_caret_geometry() {
    let source = "مرحبا e\u{301} 👩\u{200d}🚀 abc אבג";
    let line = shell_line(body_font(), source);
    let field = Rect {
        x: -600,
        y: 270,
        width: 40,
        height: body_font().line_height,
    };
    for stop in &line.carets {
        let geometry = text_geom(source, stop.caret, None, None, field);
        assert!(
            Arc::ptr_eq(&line, &geometry.line),
            "scrolling does not reshape cut Arabic/ligatures"
        );
        let cursor = geometry.caret.unwrap();
        assert!(cursor.x >= field.x && cursor.x <= field.right());
        let expected = geometry.origin_x + line.caret_x(stop.caret).unwrap().round() as i32;
        assert_eq!(cursor.x, expected);
        for scale in [100, 150, 200] {
            let grid = grid(scale);
            let mut elements = Vec::new();
            geometry.paint(&mut elements, grid, body_font(), text_rgba());
            assert!(elements.iter().all(|element| element.rectangle.fits(field)));
            assert_eq!(
                geometry.caret.unwrap(),
                cursor,
                "candidate geometry stays logical across device scales"
            );
        }
    }
}

#[test]
fn preedit_is_transient_geometry_with_no_committed_or_cached_text() {
    let source = "A界Z";
    clear_text_caches();
    let preedit = seeddesk_ui::composition::Preedit {
        text: "候補".into(),
        cursor_begin: 0,
        cursor_end: 3,
    };
    let field = Rect {
        x: 30,
        y: 40,
        width: 150,
        height: 24,
    };
    let geometry = text_geom(source, caret(4), Some(1..4), Some(&preedit), field);
    assert_eq!(source, "A界Z");
    assert_eq!(geometry.line.source_len, "A候補Z".len());
    assert!(!geometry.preedit.is_empty());
    assert!(!geometry.selection.is_empty());
    assert_eq!(
        geometry.caret.unwrap().x,
        field.x + geometry.line.caret_x(caret(1)).unwrap().round() as i32
    );
    let inside = geometry.line.caret_x(caret(4)).unwrap();
    assert_eq!(
        geometry
            .hit_test(f64::from(field.x) + f64::from(inside))
            .byte,
        1
    );
    assert_text_caches_empty();
    let hidden = seeddesk_ui::composition::Preedit {
        cursor_begin: -1,
        cursor_end: -1,
        ..preedit
    };
    let geometry = text_geom(source, Caret::default(), None, Some(&hidden), field);
    assert!(geometry.caret.is_none());
    assert!(!geometry.preedit.is_empty());
}

#[test]
fn active_preedit_layout_is_shared_by_paint_caret_hit_and_scale_changes() {
    clear_shell_preedit_layout();
    let before = preedit_layout_build_count();
    let target = seeddesk_ui::composition::Target {
        identity: 42,
        revision: 7,
    };
    let source = "abc אבג 中文";
    let preedit = seeddesk_ui::composition::Preedit {
        text: "候補e\u{301}".into(),
        cursor_begin: 0,
        cursor_end: 3,
    };
    let font = body_font();
    let caret = caret(8);
    let field = Rect {
        x: -590,
        y: 270,
        width: 120,
        height: 24,
    };
    let compose = |font, preedit: &_, target, field: Rect| {
        ShellTextGeometry::composing(
            font,
            source,
            caret,
            Some(2..8),
            Some((preedit, target)),
            field,
            Rect { width: 1, ..field },
        )
    };
    let geometry = compose(font, &preedit, target, field);
    let line = Arc::clone(&geometry.line);
    let cursor = geometry.anchor;
    for scale in [100, 125, 175, 200] {
        let geometry = compose(font, &preedit, target, field);
        assert!(Arc::ptr_eq(&geometry.line, &line));
        assert_eq!(geometry.anchor, cursor);
        let mut painted = Vec::new();
        geometry.paint(&mut painted, grid(scale), font, text_rgba());
        assert!(!painted.is_empty());
        assert!(painted.iter().all(|element| element.rectangle.fits(field)));
        assert_eq!(geometry.hit_test(f64::from(cursor.x)).byte, 2);
    }
    let moved_cursor = seeddesk_ui::composition::Preedit {
        cursor_begin: 3,
        cursor_end: 3,
        ..preedit.clone()
    };
    let moved_field = Rect {
        x: field.x + 10,
        width: 40,
        ..field
    };
    let geometry = compose(font, &moved_cursor, target, moved_field);
    assert!(Arc::ptr_eq(&geometry.line, &line));
    assert_eq!(preedit_layout_build_count(), before + 1);
    assert_eq!(preedit_layout_owner(), Some(target));
    clear_shell_preedit_layout();
    assert_eq!(preedit_layout_owner(), None);
    let next = seeddesk_ui::composition::Target {
        revision: 8,
        ..target
    };
    let _ = compose(font, &preedit, next, field);
    assert_eq!(preedit_layout_build_count(), before + 2);
    let _ = compose(
        ShellFont {
            size: font.size + 1.0,
            ..font
        },
        &preedit,
        next,
        field,
    );
    assert_eq!(preedit_layout_build_count(), before + 3);
    clear_shell_preedit_layout();
}

#[test]
fn sensitive_shell_geometry_keeps_plaintext_out_of_text_caches() {
    clear_text_caches();
    let source = "مرحبا e\u{301} 👩\u{200d}🚀 中文";
    let field = Rect {
        x: -590,
        y: 270,
        width: 40,
        height: 24,
    };
    let geometry = ShellTextGeometry::sensitive(
        body_font(),
        source,
        caret(source.len()),
        Some(0..source.len()),
        field,
        Rect { width: 1, ..field },
    );
    let boundaries = text_layout::grapheme_boundaries(source);
    assert!(geometry
        .line
        .glyphs
        .iter()
        .all(|glyph| boundaries.contains(&glyph.source.start)
            && boundaries.contains(&glyph.source.end)));
    let cursor = geometry.caret.unwrap();
    assert_eq!(
        cursor.x,
        geometry.origin_x + geometry.line.caret_x(caret(source.len())).unwrap().round() as i32
    );
    let mut painted = Vec::new();
    geometry.paint(&mut painted, grid(175), body_font(), text_rgba());
    assert!(!painted.is_empty());
    assert!(painted.iter().all(|element| element.rectangle.fits(field)));
    assert_text_caches_empty();
    assert!(geometry.preedit.is_empty());
}

#[test]
fn shell_field_helpers_match_painted_carets_and_preserve_affinity_on_offset_outputs() {
    let grid = grid(175);
    let mut session = MenuSession {
        editor: Editor::with_text("abc אבג e\u{301} 中文".into()),
        ..MenuSession::default()
    };
    let layout = menu_layout_of(ShellOutput::sized(grid.output), &[], &session).unwrap();
    let field = rename_field(layout.search, layout.search_text);
    let line = shell_line(body_font(), session.editor.text());
    for stop in &line.carets {
        session.editor.place_caret_position(stop.caret, false);
        let menu_cursor = menu_text_cursor(&layout, &session.editor);
        let rename_cursor = desktop_rename_text_cursor(&session.editor, field);
        assert_eq!(menu_cursor.x, layout.search_text.x + stop.x.round() as i32);
        assert_eq!(rename_cursor.x, menu_cursor.x);
        let pointer = Point {
            x: f64::from(layout.search_text.x) + f64::from(stop.x),
            y: f64::from(menu_cursor.y),
        };
        for hit in [
            menu_text_hit_test(&layout, &session.editor, pointer),
            desktop_rename_text_hit_test(&session.editor, field, pointer),
        ] {
            assert!((line.caret_x(hit).unwrap() - stop.x).abs() < 0.001);
        }
        assert_eq!(
            menu_text_visual_move(&layout, &session.editor, true, true),
            line.visual_move(stop.caret, true)
        );
        assert_eq!(
            desktop_rename_text_visual_move(&session.editor, field, false, true),
            line.visual_move(stop.caret, false)
        );
        let mut expected = Vec::new();
        skin::field::caret(
            &mut ScenePainter::solids(&mut expected, grid),
            &shell_theme(),
            area(menu_cursor),
            &field_look(),
        );
        let mut painted = Vec::new();
        push_menu_search(&mut painted, grid, &layout, &session, true);
        assert!(
            expected.iter().all(|element| painted.contains(element)),
            "candidate anchor is the actual painted caret"
        );
    }
}

#[test]
fn shell_labels_fit_and_wrap_only_at_original_grapheme_boundaries() {
    let source = "e\u{301}👩\u{200d}🚀नमस्ते中文אבג".repeat(30);
    let font = body_font();
    let width = 110;
    let boundaries = text_layout::grapheme_boundaries(&source);
    let fitted = fitted_text(font, &source, width);
    assert!(fitted.ends_with(LABEL_CUT_MARK));
    let prefix = &fitted[..fitted.len() - LABEL_CUT_MARK.len()];
    assert!(source.starts_with(prefix) && boundaries.contains(&prefix.len()));
    assert!(text_width(font, &fitted) <= width);
    let lines = wrapped_text(font, &source, width, 3);
    assert_eq!(lines.len(), 3);
    let mut original_end = 0;
    for (index, line) in lines.iter().enumerate() {
        assert!(text_width(font, line) <= width);
        let shown = if index + 1 == lines.len() {
            line.strip_suffix(LABEL_CUT_MARK).unwrap()
        } else {
            line
        };
        assert!(source[original_end..].starts_with(shown));
        original_end += shown.len();
        assert!(boundaries.contains(&original_end));
    }
}

#[test]
fn shell_visual_arrows_collapse_a_bidi_selection_or_extend_from_its_caret() {
    let mut session = MenuSession {
        editor: Editor::with_text("abc אבג def".into()),
        ..MenuSession::default()
    };
    let layout = menu_layout_of(ShellOutput::sized(grid(100).output), &[], &session).unwrap();
    let field = rename_field(layout.search, layout.search_text);
    session.editor.place_caret(2, false);
    session.editor.place_caret(8, true);
    let left = menu_text_visual_move(&layout, &session.editor, false, false);
    let right = menu_text_visual_move(&layout, &session.editor, true, false);
    assert_eq!(left.byte, 2);
    assert_eq!(
        right.byte, 4,
        "mixed bidi selection collapses to its right visual edge"
    );
    assert_eq!(
        left,
        desktop_rename_text_visual_move(&session.editor, field, false, false)
    );
    assert_eq!(
        right,
        desktop_rename_text_visual_move(&session.editor, field, true, false)
    );
    let line = shell_line(body_font(), session.editor.text());
    assert_eq!(
        menu_text_visual_move(&layout, &session.editor, true, true),
        line.visual_move(session.editor.caret_position(), true)
    );
    assert_eq!(session.editor.selection(), Some(2..8));
    assert_eq!(session.editor.text(), "abc אבג def");
}

#[test]
fn wrapped_shell_rows_keep_paragraph_bidi_context_and_absolute_source_bytes() {
    let source = "אבג AAA BBB CCC DDD 中文 e\u{301} 👩\u{200d}🚀";
    let font = body_font();
    let rows = shell_text_rows(font, source, 46, 32);
    assert!(rows.len() > 3);
    assert!(Arc::ptr_eq(&rows, &shell_text_rows(font, source, 46, 32)));
    let mut end = 0;
    let boundaries = text_layout::grapheme_boundaries(source);
    for row in rows.iter() {
        assert!(!row.marked);
        assert_eq!(row.source.start, end);
        end = row.source.end;
        assert_eq!(row.line.source_len, source.len());
        assert!(boundaries.contains(&row.source.start) && boundaries.contains(&row.source.end));
        assert!(row
            .line
            .carets
            .iter()
            .all(|stop| boundaries.contains(&stop.caret.byte)
                && stop.caret.byte >= row.source.start
                && stop.caret.byte <= row.source.end));
        assert!(row
            .line
            .glyphs
            .iter()
            .all(|glyph| glyph.source.start >= row.source.start
                && glyph.source.end <= row.source.end));
    }
    assert_eq!(end, source.len());
    let latin = rows
        .iter()
        .find(|row| &source[row.source.clone()] == "AAA ")
        .unwrap();
    let cluster = latin
        .line
        .clusters
        .iter()
        .find(|cluster| &source[cluster.source.clone()] == "A")
        .unwrap();
    assert_eq!(
        cluster.level, 2,
        "Latin row retains the original RTL paragraph embedding"
    );
    assert!(
        cluster.x > 0.0,
        "trailing whitespace resolves at the original RTL paragraph edge"
    );
    let isolated = shell_line(font, "AAA ");
    assert_eq!(
        isolated.clusters[0].level, 0,
        "reshaping the row alone would lose its paragraph context"
    );
}

#[test]
fn wrapped_shell_rows_preserve_separators_empty_lines_and_cut_mark_source() {
    let source = "אבג AAA\n\n中文\u{2029}e\u{301} end";
    let rows = shell_text_rows(body_font(), source, 100, 16);
    assert!(
        rows.iter().any(|row| row.source.is_empty()),
        "empty paragraph reserves its row"
    );
    assert!(rows
        .iter()
        .any(|row| source[row.source.clone()].contains("中文")));
    assert!(rows
        .iter()
        .any(|row| source[row.source.clone()].contains("e\u{301}")));
    assert!(rows
        .iter()
        .all(|row| row.line.source_len == source.len() && !row.marked));
    assert_eq!(source, "אבג AAA\n\n中文\u{2029}e\u{301} end");
    let cut = shell_text_rows(body_font(), source, 46, 2);
    assert_eq!(cut.len(), 2);
    assert!(cut[1].marked);
    assert!(cut[1].line.width.round() <= 46.0);
    assert_eq!(
        cut[1].line.source_len,
        cut[1].source.end + LABEL_CUT_MARK.len()
    );
}

/// A file name's last row keeps the name's real ending after the cut mark,
/// and everything before the mark is the row's own source, in order.
#[test]
fn rows_keeping_the_end_cut_before_the_suffix_and_never_repeat_a_row() {
    let font = body_font();
    let source = "holiday photos from the beach at sunset.png.exe";
    let suffix = source.rfind('.');
    let rows = shell_text_rows_keeping_end(font, source, 60, 2, suffix);
    assert_eq!(rows.len(), 2);
    assert!(!rows[0].marked && rows[1].marked);
    let last = &rows[1];
    assert!(last.line.width.round() <= 60.0);
    assert!(last.source.start >= rows[0].source.end);
    let shown = &last.text[last.source.start..];
    assert_eq!(
        shown,
        format!("{}{LABEL_CUT_MARK}.exe", &source[last.source.clone()])
    );
    assert_eq!(last.line.source_len, last.text.len());
    assert_eq!(last.whole(source), Some(&source[last.source.start..]));

    // An end too wide to keep whole leaves as much of the ending as fits,
    // and none of what the row above already drew.
    let long = "a.bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbxyz";
    let rows = shell_text_rows_keeping_end(font, long, 60, 2, long.rfind('.'));
    let last = rows.last().unwrap();
    assert!(last.marked && last.line.width.round() <= 60.0);
    assert!(last.text.ends_with("xyz"));
    let kept = last.text.len() - last.text.rfind(LABEL_CUT_MARK).unwrap() - LABEL_CUT_MARK.len();
    assert!(long.len() - kept >= last.source.start);

    let plain = shell_text_rows(font, source, 60, 2);
    let none = shell_text_rows_keeping_end(font, source, 60, 2, None);
    assert_eq!(plain.len(), none.len());
    for (plain, none) in plain.iter().zip(none.iter()) {
        assert_eq!(plain.source, none.source);
        assert_eq!(&*plain.text, &*none.text);
    }
    let fits = shell_text_rows_keeping_end(font, "a.png", 60, 2, Some(1));
    assert_eq!(fits.len(), 1);
    assert!(!fits[0].marked);
}

#[test]
fn pam_instruction_rows_keep_graphemes_and_paragraph_geometry() {
    let source = "אבג AAA BBB CCC\n\ne\u{301}\t👩\u{200d}🚀 中文\n";
    let (display, rows, count) = pam_text_rows(source, 46);
    assert_eq!(display, source.replace('\t', " "));
    assert_eq!(count + 1, rows.len());
    let boundaries = text_layout::grapheme_boundaries(&display);
    assert!(rows.iter().all(|row| boundaries.contains(&row.source.start)
        && boundaries.contains(&row.source.end)
        && row
            .line
            .glyphs
            .iter()
            .all(|glyph| boundaries.contains(&glyph.source.start)
                && boundaries.contains(&glyph.source.end))));
    assert!(rows.iter().take(count).any(|row| row.source.is_empty()));
    let latin = rows
        .iter()
        .find(|row| &display[row.source.clone()] == "AAA ")
        .unwrap();
    let cluster = latin
        .line
        .clusters
        .iter()
        .find(|cluster| &display[cluster.source.clone()] == "A")
        .unwrap();
    assert_eq!(cluster.level, 2);
    for (source, expected) in [("", 0), ("\n", 1), ("a\n", 1), ("a\n\n", 2)] {
        assert_eq!(pam_text_rows(source, 100).2, expected);
    }
}

#[test]
fn choosing_other_forms_for_chinese_characters_reshapes_every_cached_text() {
    adopt_preferred_han(None);
    clear_text_caches();
    let fill = || {
        let line = shell_line(body_font(), "Settings");
        let rows = shell_text_rows(body_font(), "Settings", 400, 1);
        assert!(!rows.is_empty());
        line
    };
    let rows = text_row_cache_count;
    let widths = || TEXT_WIDTHS.with(|cache| cache.borrow().entries.len());
    let before = fill();
    assert!(widths() > 0 && rows() > 0);
    // The same forms again keep what was shaped.
    adopt_preferred_han(None);
    assert!(Arc::ptr_eq(&before, &shell_line(body_font(), "Settings")));
    adopt_preferred_han(Some("ja"));
    assert_eq!((widths(), rows()), (0, 0), "nothing shaped before stays");
    assert!(TEXT_RASTERS.with(|cache| cache.borrow().entries.is_empty()));
    assert_eq!(shell_language().preferred_han, Some("ja"));
    let after = fill();
    assert!(!Arc::ptr_eq(&before, &after));
    // Latin letters shape as they did: the forms reach only East Asian runs.
    assert_eq!(*before, *after);
    adopt_preferred_han(None);
}
