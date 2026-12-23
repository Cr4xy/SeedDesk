use super::super::*;
use crate::tests_prelude::*;

#[test]
fn every_other_table_row_is_drawn_on_a_band_that_holds_its_whole_line() {
    let font = test_font();
    let chat = answered("| Scope | Work |\n| --- | --- |\n| one | first |\n| two | second |");
    let layout = transcript_of(&chat, &font);
    let lines = &layout.blocks[0].lines;
    let banded = &lines[1];
    assert_eq!(
        banded.decoration,
        Some(markdown::Decoration::Band(banded.width)),
        "the first body row is the one banded"
    );
    let bubble = themed(|palette| palette.transcript.answer_bubble);
    let drawn = drawn_line_background(banded, banded.width + 6);
    let band = band_color(bubble);
    assert_ne!(band, bubble, "a band is something the reader can see");
    assert!(
        drawn.iter().all(|row| {
            (0..banded.width as usize).all(|column| row[column] == (band.0, band.1, band.2))
        }),
        "the band stands behind every row and column of the line it belongs to"
    );
    assert!(
        drawn
            .iter()
            .all(|row| row[banded.width as usize] == (bubble.0, bubble.1, bubble.2)),
        "and stops exactly at the width the table gave it"
    );
    assert_eq!(
        lines[2].decoration, None,
        "the row beside it is left on the bubble's own color"
    );
}

#[test]
fn a_long_last_cell_keeps_its_column_after_the_cells_beside_it_end() {
    let font = test_font();
    let long = "The policy is only that nothing edits the system login configuration. \
                Logging in is the greeter's job, which supports fingerprints. Unlocking \
                the lock screen is allowed through an administrator file; it is just \
                undocumented and untested, so what is missing is a guide and a tested setup.";
    let chat = answered(&format!(
        "| Item | Text | Assessment |\n| --- | --- | --- |\n| Login | Short quote. | {long} |"
    ));
    let layout = transcript_of(&chat, &font);
    let lines = &layout.blocks[0].lines;
    assert!(
        lines.len() > 3,
        "the long cell wraps over lines where only it still has text"
    );
    assert!(lines.iter().all(|line| line.table));
    let width = lines[0].width;
    let column = lines[1].runs.last().expect("the body row's last cell").x;
    for line in &lines[1..] {
        assert_eq!(
            line.width, width,
            "a row line is never flowed again as prose, which would narrow it: {:?}",
            line.text
        );
        let run = line
            .runs
            .last()
            .expect("the long cell has text on every line");
        assert_eq!(
            run.x, column,
            "every line of the cell starts at its column, not past the separators before it: {:?}",
            line.text
        );
        let glyph = line
            .shaped
            .as_ref()
            .and_then(|shaped| {
                shaped
                    .glyphs
                    .iter()
                    .find(|glyph| glyph.source.start >= run.range.start)
            })
            .expect("the cell's text is shaped");
        assert!(
            (glyph.x - column as f32).abs() < 1.0,
            "and is drawn there: {:?}",
            line.text
        );
    }
    let read: Vec<&str> = lines[1..]
        .iter()
        .map(|line| line.text.rsplit(" | ").next().unwrap().trim_end())
        .collect();
    assert_eq!(read.join(" "), long, "and reads back as the cell it wraps");
}

#[test]
fn a_heading_is_given_the_rows_its_size_needs() {
    let font = test_font();
    let chat = answered("# Heading\nbody");
    let layout = transcript_of(&chat, &font);
    let (heading, body) = (&layout.blocks[0].lines[0], &layout.blocks[0].lines[1]);
    assert!(heading.size > body.size && heading.height > body.height);
    assert_eq!(
        (body.height, body.baseline),
        (message_line_height(), message_text_baseline()),
        "body text keeps exactly the line box the conversation always drew it in"
    );
    assert_eq!(
        layout.blocks[0]
            .line_offsets
            .iter()
            .map(|offset| BUBBLE_TEXT_TOP.saturating_add(*offset))
            .collect::<Vec<_>>(),
        vec![BUBBLE_TEXT_TOP, BUBBLE_TEXT_TOP + heading.height],
        "and the body stands under the whole of the heading"
    );
}

#[test]
fn the_transcript_font_draws_the_artist_palette_instead_of_a_missing_glyph() {
    let font = test_font();
    let character = '\u{1f3a8}';
    let (_, glyph) = font.glyph(character);
    assert_ne!(glyph, 0, "a loaded face maps the artist palette");

    let (metrics, bitmap) = font.rasterize(character, message_text_size());
    assert!(metrics.width > 0 && metrics.height > 0);
    assert!(
        bitmap.iter().any(|alpha| *alpha != 0),
        "the mapped artist palette leaves visible ink"
    );
}

const DISPLAY_FIXTURE: &str = include_str!("../../../../tests/fixtures/input-method-display.md");
const FLOWCHART: &str = "flowchart LR\n    A[\"Application text field\"] <-->|text-input| B[\"Compositor\"]\n    B <-->|input-method| C[\"Input method service\"]";
const COMPARISON: &str = markdown::mermaid::COMPOSITOR_COMPARISON;
const COMPARISON_GROUPS: [(&str, &[usize]); 2] =
    [("Omarchy", &[0, 1, 2]), ("SeedDesk", &[3, 4, 5])];

#[test]
fn cjk_coverage_uses_real_distinct_glyphs_and_preserves_latin_and_emoji() {
    let font = test_font();
    let mut glyphs = std::collections::HashSet::new();
    for character in "你好東京とうきょう".chars() {
        let (face, glyph) = font.glyph(character);
        assert_ne!(glyph, 0, "{character} must not be tofu");
        glyphs.insert(glyph);
        for size in [15.0, 30.0] {
            let (metrics, ink) = font.rasterize(character, size);
            assert!(ink.iter().any(|alpha| *alpha > 0));
            let missing = seeddesk_ui::text_layout::raster::rasterize(&face, 0, size).unwrap();
            assert_ne!(ink.as_ref(), missing.mask.as_slice());
            assert_eq!(metrics, font.metrics(character, size));
            assert!(
                (metrics.advance_width - size).abs() < 0.01,
                "CJK has its full-width advance"
            );
            let (height, baseline) = message_line_box(size);
            assert!(baseline - metrics.height as i32 - metrics.ymin >= 0);
            assert!(baseline - metrics.ymin <= height);
        }
    }
    assert_eq!(glyphs.len(), "你好東京とうきょ".chars().count());
    for character in "Hello 123 🎨😀".chars() {
        let (face, glyph) = font.glyph(character);
        let (metrics, bitmap) = font.rasterize(character, 15.0);
        let expected = seeddesk_ui::text_layout::raster::rasterize(&face, glyph, 15.0).unwrap();
        assert_eq!(metrics.advance_width, expected.advance);
        assert_eq!(bitmap.as_ref(), expected.mask.as_slice());
    }
}

#[test]
fn cjk_wrapping_selection_copy_and_code_use_the_drawn_advances() {
    let font = test_font();
    let expected = "你好 東京 とうきょう";
    for source in [
        expected.to_owned(),
        format!("`{expected}`"),
        format!("```text\n{expected}\n```"),
    ] {
        let chat = answered(&source);
        for width in [380, 520, 980] {
            let layout = layout_transcript(
                &font,
                &chat,
                200,
                width,
                900,
                content_top(),
                false,
                None,
                1,
                1.0,
            );
            let lines = &layout.blocks[0].lines;
            for line in lines.iter().filter(|line| !line.text.is_empty()) {
                let font = font.for_line(line);
                for run in &line.runs {
                    let mut x = run.x as f32;
                    for (byte, character) in line.text[run.range.clone()].char_indices() {
                        let at = run.range.start + byte;
                        let advance = font.metrics(character, line.size).advance_width;
                        assert!(
                            (line.column_at(at, |t| text_width(font, t, line.size)) - x).abs()
                                < 0.01
                        );
                        assert_eq!(
                            line.byte_at_column(x + advance * 0.25, |c| font
                                .metrics(c, line.size)
                                .advance_width),
                            at
                        );
                        assert_eq!(
                            line.byte_at_column(x + advance * 0.75, |c| font
                                .metrics(c, line.size)
                                .advance_width),
                            at + character.len_utf8()
                        );
                        x += advance;
                    }
                }
                assert!(
                    text_width(font, line.text.trim_end(), line.size) <= line.width as f32 + 1.0
                );
            }
            let mut selection = LineSelection::begin(TextPosition { line: 0, byte: 0 });
            selection.drag_to(TextPosition {
                line: lines.len() - 1,
                byte: lines.last().unwrap().text.len(),
            });
            assert_eq!(
                try_selected_transcript_text(selection, &layout, 4096).unwrap(),
                expected
            );
            if source.starts_with("```") {
                let code = lines[0].code.clone().unwrap();
                assert_eq!(&source[code], expected);
            }
        }
    }
}

#[test]
fn a_fenced_block_keeps_the_columns_it_was_written_in() {
    // Characters drawn under one another in a fence — a diagram's connectors
    // under the arguments they label — line up only when every character
    // takes the same width, so the block is drawn in the code font.
    let font = test_font();
    let narrow = "il.|,;";
    let wide = "MW@#%m";
    let source = format!("{narrow}\n{wide}\n```\n{narrow}\n{wide}\n```");
    let layout = layout_transcript(
        &font,
        &answered(&source),
        200,
        980,
        900,
        content_top(),
        false,
        None,
        1,
        1.0,
    );
    let lines = &layout.blocks[0].lines;
    let drawn = |text: &str, code: bool| {
        let line = lines
            .iter()
            .find(|line| line.text == text && line.is_code_block() == code)
            .unwrap_or_else(|| panic!("{text:?} is laid out"));
        line.shaped.as_ref().expect("a drawn line is shaped").width - line.runs[0].x as f32
    };
    assert!(
        drawn(wide, false) > drawn(narrow, false) * 1.5,
        "prose stays in the proportional face"
    );
    assert!(
        (drawn(wide, true) - drawn(narrow, true)).abs() < 0.5,
        "every character of a fenced block takes the same width"
    );
    let code = lines
        .iter()
        .find(|line| line.text == wide && line.is_code_block())
        .expect("the code line");
    let mut panel = code.clone();
    panel.runs.clear();
    assert_ne!(
        painted_lines(&font, std::slice::from_ref(code), 980, 1),
        painted_lines(&font, &[panel], 980, 1),
        "the code font's glyphs are drawn, not only measured"
    );
}

#[test]
fn mermaid_fences_keep_exact_source_and_never_render_a_streamed_prefix() {
    let font = test_font();
    let metrics = markdown::Metrics {
        size: message_text_size(),
        advance: &|c, size| font.metrics(c, size).advance_width,
        code_advance: &|c, size| font.code().metrics(c, size).advance_width,
        line_box: &message_line_box,
        fences: Default::default(),
        captions: Default::default(),
    };
    for (chart, drawn) in [(FLOWCHART, (3, 2, 0)), (COMPARISON, (6, 4, 2))] {
        let source = format!("```mermaid\n{chart}\n```");
        for end in source.char_indices().map(|(at, _)| at) {
            let lines = markdown::layout(&source[..end], markdown::Room::of(980), &metrics);
            assert!(lines.iter().all(|line| line.diagram.is_none()));
            assert!(lines
                .iter()
                .flat_map(|line| &line.runs)
                .all(|run| run.link.is_none()));
        }
        let lines = markdown::layout(&source, markdown::Room::of(980), &metrics);
        assert_eq!(lines.len(), 1);
        let diagram = lines[0].diagram.as_ref().unwrap();
        assert_eq!(
            (
                diagram.nodes.len(),
                diagram.edges.len(),
                diagram.groups.len()
            ),
            drawn
        );
        assert_eq!(&source[lines[0].code.clone().unwrap()], chart);
        let layout = transcript_of(&answered(&source), &font);
        let key = CodeBlockKey {
            block: 0,
            source: lines[0].code.as_ref().unwrap().start,
        };
        assert_eq!(
            laid_out_code(&layout, key),
            Some(chart),
            "the copy hands back the source, <br/> and all, never the drawn labels"
        );
    }
    for source in [
        "```mermaid\nsequenceDiagram\nA->>B: hello\n```",
        "````mermaid\nflowchart LR\nA --> B\n```",
        "```mermaid\nflowchart TB\nsubgraph G\nsubgraph H\nA\nend\nend\n```",
        "```mermaid\nflowchart TB\nsubgraph G\nA --> B\n```",
        "```mermaid\nflowchart TB\nA[\"one<br>two<b>three</b>\"]\n```",
    ] {
        let lines = markdown::layout(source, markdown::Room::of(980), &metrics);
        assert!(lines.iter().all(|line| line.diagram.is_none()));
        assert!(lines
            .iter()
            .any(|line| line.text.contains("Mermaid source")));
        assert!(lines.iter().any(|line| line.code.is_some()));
    }
}

#[test]
fn a_chart_costs_the_cache_its_geometry_and_adds_no_target_to_press() {
    for chart in [FLOWCHART, COMPARISON] {
        a_chart_costs_the_cache_its_geometry_and_adds_no_target(chart);
    }
}

fn a_chart_costs_the_cache_its_geometry_and_adds_no_target(source: &str) {
    let font = test_font();
    let text = format!("```mermaid\n{source}\n```\n\n[Later link](https://example.com)");
    let chat = answered(&text);
    let layout = transcript_of(&chat, &font);
    assert!(
        Arc::ptr_eq(&layout, &transcript_of(&chat, &font)),
        "an unchanged transcript is laid out once"
    );
    let lines = layout.blocks[0].lines.to_vec();
    let chart = lines
        .iter()
        .position(|line| line.diagram.is_some())
        .expect("a closed fence draws its chart");
    assert!(
        lines[chart].runs.is_empty(),
        "a chart's geometry is drawn behind the line and carries no run, so \
         nothing in it can be pressed, linked, or swept into a selection"
    );
    assert_eq!(
        &text[lines[chart].code.clone().unwrap()],
        source,
        "while the copy control over it still hands back the exact source"
    );
    assert_eq!(
        lines
            .iter()
            .flat_map(|line| &line.runs)
            .filter_map(|run| run.link.as_ref())
            .map(|link| &*link.destination)
            .collect::<Vec<_>>(),
        ["https://example.com"],
        "and the only target a press can reach is the one the message wrote"
    );
    let diagram = lines[chart].diagram.as_ref().unwrap();
    let chart_bytes = diagram.retained_bytes();
    // A clone holds no spare capacity, so two clones differ by what differs.
    let framed = (**diagram).clone();
    let mut frameless = framed.clone();
    frameless.groups = Vec::new();
    assert_eq!(
        framed.retained_bytes() - frameless.retained_bytes(),
        framed.groups.len() * std::mem::size_of::<markdown::mermaid::GroupBox>(),
        "a group's frame is counted with the rest of the chart"
    );
    let rich = MarkdownMessageLayout::from_lines(lines.clone(), vec![], false);
    let mut plain = lines;
    plain[chart].diagram = None;
    let plain = MarkdownMessageLayout::from_lines(plain, vec![], false);
    assert_eq!(
        cached_markdown_message_bytes(0, &rich) - cached_markdown_message_bytes(0, &plain),
        chart_bytes
    );
}

#[test]
fn transcript_display_fixture_renders_at_available_widths_and_scales() {
    let font = test_font();
    let metrics = markdown::Metrics {
        size: message_text_size(),
        advance: &|c, size| font.metrics(c, size).advance_width,
        code_advance: &|c, size| font.code().metrics(c, size).advance_width,
        line_box: &message_line_box,
        fences: Default::default(),
        captions: Default::default(),
    };
    for width in [260, 600, 980] {
        let lines = markdown::layout(DISPLAY_FIXTURE, markdown::Room::of(width - 24), &metrics);
        assert_eq!(
            lines.iter().filter(|line| line.diagram.is_some()).count(),
            1
        );
        for scale in [1, 2] {
            let pixels = painted_lines(&font, &lines, width, scale);
            assert!(
                pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|pixel| pixel[2] > 180)
                    .count()
                    > 1000
            );
            let device_width = (width * scale) as u32;
            crate::frontend::headless::frames::keep(
                &format!("display-{width}-{scale}x"),
                &pixels,
                device_width,
                (pixels.len() / 4) as u32 / device_width,
            );
        }
    }
}

fn display_bubble() -> Color {
    themed(|palette| palette.transcript.answer_bubble)
}

/// Paints lines at scale on a width-wide canvas with a 12px margin on all sides (+24 height),
/// returning 4-byte pixels in the canvas's own byte order.
fn painted_lines(font: &Font, lines: &[markdown::Line], width: i32, scale: i32) -> Vec<u8> {
    let height = lines.iter().map(|line| line.height).sum::<i32>() + 24;
    let (device_width, device_height) = (width * scale, height * scale);
    let mut pixels = vec![0; (device_width * device_height * 4) as usize];
    let mut canvas = Canvas::over(&mut pixels, device_width, device_height, scale as f32);
    fill(&mut canvas, display_bubble());
    let mut top = 12;
    for line in lines {
        draw_line_background(
            &mut canvas,
            font,
            line,
            &[],
            12,
            top,
            display_bubble(),
            0,
            height,
        );
        for run in &line.runs {
            draw_message_run(
                &mut canvas,
                font,
                12 + run.x,
                top,
                line,
                run,
                display_bubble(),
                0.0,
                0,
                height,
                None,
            );
        }
        top += line.height;
    }
    pixels
}

#[test]
fn the_compositor_comparison_paints_titled_frames_at_available_widths_and_scales() {
    let font = test_font();
    let metrics = markdown::Metrics {
        size: message_text_size(),
        advance: &|c, size| font.metrics(c, size).advance_width,
        code_advance: &|c, size| font.code().metrics(c, size).advance_width,
        line_box: &message_line_box,
        fences: Default::default(),
        captions: Default::default(),
    };
    let source = format!("Two desktops, layer by layer:\n\n```mermaid\n{COMPARISON}\n```");
    let ink = rule_color(display_bubble());
    let panel = code_fill(display_bubble());
    let fill = group_fill(display_bubble());
    assert!(
        ink != fill && fill != panel && panel != display_bubble(),
        "a frame's line, its fill and a node's fill are three things to see"
    );
    let (line_height, baseline) = message_line_box(message_text_size());
    for width in [260, 600, 980] {
        let lines = markdown::layout(&source, markdown::Room::of(width - 24), &metrics);
        let chart = lines
            .iter()
            .position(|line| line.diagram.is_some())
            .unwrap_or_else(|| panic!("the comparison is drawn at {width}"));
        let diagram = lines[chart].diagram.as_ref().unwrap();
        markdown::mermaid::assert_legible(diagram, (line_height, baseline), &COMPARISON_GROUPS);
        let (omarchy, seeddesk) = (&diagram.groups[0], &diagram.groups[1]);
        if width == 980 {
            assert_eq!(
                omarchy.y, seeddesk.y,
                "a wide transcript sets the groups side by side"
            );
        } else {
            assert!(
                omarchy.y + omarchy.height < seeddesk.y,
                "a narrow one stacks them at {width}"
            );
        }
        let chart_top = 12 + lines[..chart].iter().map(|line| line.height).sum::<i32>();
        for scale in [1, 2] {
            let pixels = painted_lines(&font, &lines, width, scale);
            let device_width = (width * scale) as u32;
            crate::frontend::headless::frames::keep(
                &format!("comparison-{width}-{scale}x"),
                &pixels,
                device_width,
                (pixels.len() / 4) as u32 / device_width,
            );
            let at = |x: i32, y: i32| {
                let index =
                    (((chart_top + y) * scale * width * scale + (12 + x) * scale) * 4) as usize;
                Color(pixels[index + 2], pixels[index + 1], pixels[index])
            };
            for frame in &diagram.groups {
                let middle = frame.y + frame.height / 2;
                assert_eq!(
                    at(frame.x, middle),
                    ink,
                    "a frame's edge at {width}, {scale}x"
                );
                assert_eq!(at(frame.x + frame.width - 1, middle), ink);
                assert_eq!(at(frame.x + 3, middle), fill, "and its fill inside");
            }
            for node in &diagram.nodes {
                let middle = node.y + node.height / 2;
                assert_eq!(
                    at(node.x, middle),
                    ink,
                    "a node's edge at {width}, {scale}x"
                );
                assert_eq!(at(node.x + 2, middle), panel, "on the panel's darker fill");
            }
            for label in &diagram.labels {
                let lit = (label.x..label.x + label.width)
                    .flat_map(|x| {
                        (label.baseline - baseline..label.baseline - baseline + line_height)
                            .map(move |y| (x, y))
                    })
                    .filter(|&(x, y)| at(x, y).0 > 180)
                    .count();
                assert!(lit > 0, "{label:?} is painted at {width}, {scale}x");
            }
            for edge in &diagram.edges {
                assert!(edge.start_arrow && edge.end_arrow);
                let first = edge.points[0];
                let last = *edge.points.last().unwrap();
                for (tip, from) in [
                    (first, *edge.points.iter().find(|&&p| p != first).unwrap()),
                    (
                        last,
                        *edge.points.iter().rev().find(|&&p| p != last).unwrap(),
                    ),
                ] {
                    let dx = (tip.0 - from.0).signum();
                    let dy = (tip.1 - from.1).signum();
                    for wing in [
                        (tip.0 - dx * 7 + dy * 4, tip.1 - dy * 7 - dx * 4),
                        (tip.0 - dx * 7 - dy * 4, tip.1 - dy * 7 + dx * 4),
                    ] {
                        assert_eq!(at(wing.0, wing.1), ink, "the arrowhead at {tip:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn flowchart_clipping_matches_the_full_raster_including_descenders_and_arrows() {
    for chart in [FLOWCHART, COMPARISON] {
        for width in [260, 960] {
            clipping_matches_the_full_raster(chart, width);
        }
    }
}

fn clipping_matches_the_full_raster(chart: &str, room: i32) {
    let font = test_font();
    let metrics = markdown::Metrics {
        size: message_text_size(),
        advance: &|c, size| font.metrics(c, size).advance_width,
        code_advance: &|c, size| font.code().metrics(c, size).advance_width,
        line_box: &message_line_box,
        fences: Default::default(),
        captions: Default::default(),
    };
    let source = format!("```mermaid\n{chart}\n```");
    let line = markdown::layout(&source, markdown::Room::of(room), &metrics).remove(0);
    let diagram = line.diagram.as_ref().unwrap();
    let node = &diagram.nodes[0];
    let descender =
        node.y + node.height / 2 + message_text_baseline() - message_line_height() / 2 + 1;
    // Clips across a frame's top edge, through its title, and across its foot.
    let frames = diagram.groups.iter().flat_map(|frame| {
        [
            (frame.y - 2, frame.y + 3),
            (frame.y + 4, frame.y + 20),
            (frame.y + frame.height - 3, frame.y + frame.height + 2),
        ]
    });
    for scale in [1, 2] {
        let (width, height) = (line.width * scale, line.height * scale);
        let paint = |top, bottom| {
            let mut pixels = vec![19; (width * height * 4) as usize];
            let mut canvas = Canvas::over(&mut pixels, width, height, scale as f32);
            draw_line_background(
                &mut canvas,
                &font,
                &line,
                &[],
                0,
                0,
                display_bubble(),
                top,
                bottom,
            );
            pixels
        };
        let full = paint(0, line.height);
        for (top, bottom) in [
            (1, line.height - 1),
            (descender, descender + 4),
            (node.y + 2, node.y + node.height - 2),
        ]
        .into_iter()
        .chain(frames.clone())
        {
            let clipped = paint(top, bottom);
            for row in 0..height {
                let range = (row * width * 4) as usize..((row + 1) * width * 4) as usize;
                if (top * scale..bottom * scale).contains(&row) {
                    assert_eq!(
                        &clipped[range.clone()],
                        &full[range],
                        "clipped row {row} at scale {scale}"
                    );
                } else {
                    assert!(clipped[range].iter().all(|byte| *byte == 19));
                }
            }
        }
    }
}

#[test]
fn a_diff_and_its_bar_read_on_every_bubble_of_every_shipped_theme() {
    use markdown::DiffTone::{Added, Hunk, Removed};
    use seeddesk_ui::appearance::{self, contrast_ratio, theme, Ink, Snapshot};
    let _restore = crate::frontend::headless::RestoreAppearance::with_default();
    for shipped in theme::SHIPPED {
        for high_contrast in [false, true] {
            let mut snapshot = Snapshot::default();
            snapshot.preferences.theme = theme::ThemeName::new(shipped.name).unwrap();
            snapshot.preferences.high_contrast = high_contrast;
            appearance::adopt(snapshot);
            let shown = |color: Color, ink: Ink| {
                let color = color.presented(ink);
                [color.0, color.1, color.2]
            };
            let bubbles = crate::themed(|palette| palette.transcript.answer_bubble);
            for bubble in [
                bubbles,
                crate::themed(|palette| palette.transcript.user_bubble),
                crate::themed(|palette| palette.transcript.system_bubble),
                crate::themed(|palette| palette.transcript.instruction_bubble),
                crate::failure_bubble_color(),
                window_background_color(),
            ] {
                let ground = shown(code_fill(bubble), Ink::Fill);
                let inks = [Added, Removed, Hunk].map(|tone| diff_text_color(tone, bubble));
                for ink in inks {
                    let ratio = contrast_ratio(shown(ink, Ink::Text), ground);
                    assert!(
                        ratio >= MINIMUM_TEXT_CONTRAST,
                        "{} (high contrast {high_contrast}): {ink:?} on {bubble:?} is {ratio:.2}",
                        shipped.name
                    );
                }
                let ratio = contrast_ratio(shown(message_text_color(), Ink::Text), ground);
                assert!(
                    ratio >= MINIMUM_TEXT_CONTRAST,
                    "{} (high contrast {high_contrast}): the language is {ratio:.2} on {bubble:?}",
                    shipped.name
                );
                assert_ne!(inks[0], inks[1], "{}: added reads as removed", shipped.name);
            }
        }
    }
}

#[test]
fn a_diff_is_drawn_in_the_colours_of_its_lines() {
    let font = test_font();
    let layout = transcript_of(
        &answered("```diff\n+MMMM\n-MMMM\n@@ MMMM\n MMMM\n```"),
        &font,
    );
    let lines = &layout.blocks[0].lines;
    let bubble = display_bubble();
    use markdown::DiffTone::{Added, Hunk, Plain, Removed};
    let inks = [Added, Removed, Hunk, Plain].map(|tone| diff_text_color(tone, bubble));
    for (line, own) in lines.iter().zip(inks) {
        let pixels = painted_lines(&font, std::slice::from_ref(line), 980, 1);
        let holds = |ink: Color| {
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[..3] == [ink.2, ink.1, ink.0])
        };
        for ink in inks {
            assert_eq!(holds(ink), ink == own, "{:?} and {ink:?}", line.text);
        }
    }
}

#[test]
fn the_transcript_speaks_german_where_the_window_does() {
    use seeddesk_locale::{presentation::with_preferences, Language, Preferences};
    let german = Preferences {
        language: Language::German,
        ..Preferences::default()
    };
    let font = test_font();
    let source = "```mermaid\nflowchart TD\n  A --> B";
    let chat = answered(source);
    let caption = |layout: &TranscriptLayout| layout.blocks[0].lines[0].text.clone();
    assert!(caption(&transcript_of(&chat, &font)).starts_with("Mermaid source"));
    with_preferences(&german, || {
        chat.invalidate_layout();
        assert!(
            caption(&transcript_of(&chat, &font)).starts_with("Mermaid-Quelltext"),
            "a message laid out in English is laid out again in German"
        );
        let style = code_bar_style(&font);
        for held in [false, true] {
            let room = style.control - CODE_COPY_TEXT_INSET * 2;
            assert_eq!(
                fit_text_prefix(&font, code_copy_label(held), room, style.label_size),
                code_copy_label(held),
                "the control has room for its whole label"
            );
        }
        assert_eq!(code_copy_label(false), "Kopieren");
        assert_eq!(
            FindControl::ALL.map(FindControl::label),
            ["Zurück", "Weiter", "Fertig"]
        );
        let mut find = TranscriptFind::new();
        find.query.insert_str("menu");
        assert_eq!(find_counter_label(&find), "Keine Treffer");
        crate::localization::prepare_controls(&font);
        let size = crate::themed_text(|typography| typography.transcript.message_button);
        for (width, label) in [
            (open_message_button_width(), open_message_button_label()),
            (
                save_template_button_width(),
                crate::ui::view::panels_localization::text("p0663"),
            ),
        ] {
            assert!(
                text_width(&font, label, size) <= (width - 14) as f32,
                "{label:?} is cut short in {width}"
            );
        }
    });
    crate::localization::prepare_controls(&font);
}
