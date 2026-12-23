use super::super::{layout::draft::*, style::*, support::*};
use super::media::*;
use crate::ui::skins::{self, looks};
use seeddesk_ui::appearance::skin::State;

pub(crate) const PROMPT_SUGGESTION_HINT: &str = "   (→ or Tab to use)";

/// The size, at the designed text size, of the note along the field's foot
/// while a long message is laid out.
const LAYOUT_NOTE_SIZE: f32 = 11.0;

/// The line an empty message field shows while it offers `suggestion`: the
/// suggestion on one line, cut short where it would push the way to take it
/// out of the field, and then that way.
pub(crate) fn prompt_suggestion_placeholder(
    font: &Font,
    suggestion: &str,
    sidebar: i32,
    width: i32,
) -> String {
    let one_line = suggestion.split_whitespace().collect::<Vec<_>>().join(" ");
    let hint_width = crate::text_width(
        font,
        crate::localization::text(PROMPT_SUGGESTION_HINT),
        input_text_size(),
    )
    .ceil();
    let room = input_text_width(sidebar, width).saturating_sub(hint_width as i32);
    let mut placeholder = crate::fit_text_prefix(font, &one_line, room, input_text_size());
    placeholder.push_str(crate::localization::text(PROMPT_SUGGESTION_HINT));
    placeholder
}

/// Draw the row of buttons a mixed chat hands its turns through.
///
/// Each button names one model. The model that last spoke keeps a framed
/// tile, so the transcript's newest answer and the button that produced it
/// read as the same thing. While a turn is in flight every button is dimmed:
/// only one model may work in the chat's one worktree at a time, and a
/// control that cannot act must not look as though it can.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_handover_row(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    width: i32,
    height: i32,
    font: &Font,
    chat: &Chat,
    rows: i32,
    offered: bool,
    models: &[AgentModel],
) {
    let theme = mutator_theme();
    let palette = &theme.palette().transcript;
    let dimmed_tile = theme.color(palette.handover_tile_dimmed);
    let text_color = theme.color(if offered {
        palette.handover_text
    } else {
        palette.handover_text_dimmed
    });
    for (model, area) in handover_layout(sidebar, width, height, rows, models) {
        let accent = model.accent();
        let speaking = chat.holds_the_turn() == Some(model);
        skins::on(canvas).button(
            area,
            &looks::transcript::handover(accent, speaking, offered),
            State::REST.selected(speaking).disabled(!offered),
        );
        // The dot carries the backend, so the text can spend its whole width
        // on the model — which is what tells two options of one backend
        // apart, and what a narrow window would otherwise cut off first.
        let compact = area.width < theme.metric(90);
        let dot_size = if compact { 6 } else { 8 };
        let inset = if compact { 6 } else { 10 };
        rounded_rect(
            canvas,
            area.x + inset,
            area.y + (area.height - dot_size) / 2,
            dot_size,
            dot_size,
            dot_size / 2,
            if offered {
                accent
            } else {
                mix_color(accent, dimmed_tile, 0.55)
            },
        );
        let text_left = area.x + inset + dot_size + if compact { 3 } else { 6 };
        let text_limit = (area.x + area.width - inset - text_left).max(1);
        let text_size = theme.text(if compact { 9.0 } else { 12.0 });
        draw_text(
            canvas,
            font,
            text_left,
            area.y + area.height / 2 + theme.metric(5),
            &fit_text_prefix(
                font,
                if compact {
                    model.short_label()
                } else {
                    model.label()
                },
                text_limit,
                text_size,
            ),
            text_size,
            text_color,
        );
    }
}
#[derive(Clone, Copy)]
pub(crate) struct CachedFieldText {
    pub(crate) size: f32,
    pub(crate) line_height: i32,
    pub(crate) baseline: i32,
    pub(crate) color: Color,
    pub(crate) editor_id: usize,
}

#[allow(clippy::too_many_arguments)]
fn paint_shaped_row(
    canvas: &mut Canvas<'_>,
    font: &Font,
    geometry: &DraftGeometry,
    index: Option<&Arc<crate::ui::paint::glyph_bounds::GlyphBoundsIndex>>,
    layout: &Arc<seeddesk_ui::text_layout::LineLayout>,
    left: i32,
    baseline: i32,
    clip: Area,
    pending: &Cell<bool>,
    failed: &Cell<bool>,
    style: CachedFieldText,
) {
    if let Some(index) = index {
        let Some(owner) = &geometry.views else {
            pending.set(true);
            return;
        };
        let relative = Area {
            x: clip.x - left,
            y: clip.y - baseline,
            ..clip
        };
        match owner.paint_view(index, relative, 2.0 / canvas.scale) {
            Ok((view, more)) => {
                pending.set(pending.get() || more);
                if let Some(view) = view {
                    crate::ui::paint::draw_layout(
                        canvas,
                        font,
                        left,
                        baseline,
                        &view.line,
                        0..layout.source_len,
                        style.size,
                        style.color,
                        Default::default(),
                        clip.y,
                        clip.y + clip.height,
                    );
                }
            }
            Err(_) => failed.set(true),
        }
    } else {
        crate::ui::paint::draw_layout(
            canvas,
            font,
            left,
            baseline,
            layout,
            0..layout.source_len,
            style.size,
            style.color,
            Default::default(),
            clip.y,
            clip.y + clip.height,
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_draft_objects(
    canvas: &mut Canvas<'_>,
    font: &Font,
    positions: &[(char, f32)],
    pictures: &[DraftPicture],
    picture_rows: i32,
    left: i32,
    top: i32,
    height: i32,
) {
    if positions.is_empty() {
        return;
    }
    let pictures: std::collections::HashMap<_, _> = pictures
        .iter()
        .map(|picture| (picture.mark, picture))
        .collect();
    for (mark, x) in positions {
        if let Some(picture) = pictures.get(mark) {
            let size = draft_picture_display_size(picture, picture_rows);
            draw_picture(
                canvas,
                font,
                left + x.round() as i32 + PICTURE_GAP,
                top + height - PICTURE_INSET - size.1,
                picture,
                size,
            );
        }
    }
}

/// Paint only the glyphs in the viewport. Equal advances are clipped by
/// arithmetic and zero-advance clusters use the ink prepared by work slices.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_cached_draft_line(
    canvas: &mut Canvas<'_>,
    font: &Font,
    text_left: i32,
    clip_left: i32,
    right: i32,
    row_top: i32,
    height: i32,
    geometry: &DraftGeometry,
    source: &str,
    line: &Range<usize>,
    pictures: &[DraftPicture],
    pending: &std::cell::Cell<bool>,
    failed: &std::cell::Cell<bool>,
    style: CachedFieldText,
) {
    if geometry.shaping {
        pending.set(true);
        if let Some(previous) = &geometry.previous {
            let row = geometry
                .lines
                .partition_point(|range| range.start < line.start);
            if let Some(layout) = previous.layouts.get(row) {
                let baseline = row_top + (height - 1) * style.line_height + style.baseline;
                let clip = Area {
                    x: clip_left,
                    y: row_top,
                    width: right - clip_left,
                    height: height * style.line_height,
                };
                canvas.clipped(clip, |canvas| {
                    paint_shaped_row(
                        canvas,
                        font,
                        geometry,
                        previous.indices.get(row).and_then(Option::as_ref),
                        layout,
                        text_left,
                        baseline,
                        clip,
                        pending,
                        failed,
                        style,
                    )
                });
            }
        }
        return;
    }
    crate::frontend::international::record_row(crate::frontend::international::RowPaint {
        source_ptr: source.as_ptr() as usize,
        editor_id: style.editor_id,
        source: line.clone(),
        area: Area {
            x: clip_left,
            y: row_top,
            width: right - clip_left,
            height: height * style.line_height,
        },
        left: text_left,
        baseline: row_top + (height - 1) * style.line_height + style.baseline,
        size: style.size,
        color: style.color,
        wrapped: true,
        line_height: style.line_height,
        layout: geometry.shaped_line(line).cloned(),
    });
    if let Some(layout) = geometry.shaped_line(line) {
        let baseline = row_top + (height - 1) * style.line_height + style.baseline;
        let clip = Area {
            x: clip_left,
            y: row_top,
            width: (right - clip_left).max(0),
            height: height * style.line_height,
        };
        let row = geometry
            .lines
            .partition_point(|range| range.start < line.start);
        canvas.clipped(clip, |canvas| {
            paint_shaped_row(
                canvas,
                font,
                geometry,
                geometry.indices.get(row).and_then(Option::as_ref),
                layout,
                text_left,
                baseline,
                clip,
                pending,
                failed,
                style,
            );
            if let Some(positions) = geometry.object_positions.get(&line.start) {
                paint_draft_objects(
                    canvas,
                    font,
                    positions,
                    pictures,
                    geometry.picture_rows,
                    text_left,
                    row_top,
                    height * style.line_height,
                );
            }
        });
        return;
    }
    let base = geometry.column(line.start);
    let baseline = row_top + (height - 1) * style.line_height + style.baseline;
    let first = geometry
        .painted_glyphs
        .partition_point(|index| geometry.glyphs[*index].end <= line.start);
    let mut glyphs = geometry.painted_glyphs[first..]
        .iter()
        .map(|index| &geometry.glyphs[*index])
        .take_while(|run| run.start < line.end)
        .peekable();
    let first = geometry
        .zero_ink
        .partition_point(|ink| ink.end <= line.start);
    let mut inks = geometry.zero_ink[first..]
        .iter()
        .take_while(|ink| ink.start < line.end)
        .peekable();
    loop {
        if inks
            .peek()
            .is_some_and(|ink| glyphs.peek().is_none_or(|run| ink.start < run.start))
        {
            let ink = inks.next().expect("visible cluster exists");
            let column = (ink.column - base) as f32;
            if column + ink.right <= (clip_left - text_left) as f32
                || column + ink.left >= (right - text_left) as f32
            {
                continue;
            }
            if !failed.get() {
                match ink.prepare(font, style.size, canvas.scale, 4096) {
                    Ok(more) => pending.set(pending.get() || more),
                    Err(_) => failed.set(true),
                }
            }
            let x = canvas.device(text_left) + (column * canvas.scale).round() as i32;
            let y = canvas.device(baseline);
            for (&(dx, dy), &coverage) in &ink.coverage.borrow().pixels {
                let pixel_x = x.saturating_add(dx);
                if pixel_x >= canvas.device(clip_left) && pixel_x < canvas.device(right) {
                    crate::blend_pixel(
                        canvas,
                        pixel_x,
                        y.saturating_add(dy),
                        style.color,
                        (coverage * 255.0).round() as u8,
                    );
                }
            }
            continue;
        }
        let Some(run) = glyphs.next() else { break };
        if run.advance == 0.0 {
            continue;
        }
        let metrics = font.metrics(run.character, style.size);
        let picture = picture_at(pictures, run.character);
        if picture.is_none() && (metrics.width == 0 || metrics.height == 0) {
            continue;
        }
        let column = (run.column - base) as f32;
        let advance = run.advance;
        let left_ink = metrics.xmin as f32;
        let right_ink = picture.map_or(metrics.width as f32, |picture| {
            draft_picture_display_size(picture, geometry.picture_rows).0 as f32
                + PICTURE_GAP as f32 * 2.0
        });
        let start = (((clip_left - text_left) as f32 - column - left_ink - right_ink) / advance)
            .floor()
            .max(0.0) as usize;
        let end = (((right - text_left) as f32 - column - left_ink) / advance)
            .ceil()
            .max(0.0) as usize;
        let source_start = line.start.saturating_sub(run.start) / run.character.len_utf8();
        let source_end = (line.end.min(run.end) - run.start) / run.character.len_utf8();
        let mut encoded = [0_u8; 4];
        let glyph = run.character.encode_utf8(&mut encoded);
        for offset in start.max(source_start)..end.min(source_end) {
            let x = text_left + (column + offset as f32 * advance).round() as i32;
            if let Some(picture) = picture {
                let display_size = draft_picture_display_size(picture, geometry.picture_rows);
                draw_picture(
                    canvas,
                    font,
                    x + PICTURE_GAP,
                    picture_top(row_top, height, display_size.1),
                    picture,
                    display_size,
                );
            } else {
                draw_text(canvas, font, x, baseline, glyph, style.size, style.color);
            }
        }
    }
}

/// Draw the draft field and the optional mixed-chat handover row, returning
/// the number of field rows that constrain the transcript above them.
/// `dragged_rows` is the floor the person dragged the field's top edge to.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_draft(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    width: i32,
    height: i32,
    font: &Font,
    chat: &Chat,
    dragged_rows: i32,
    placeholder: &str,
    focused: bool,
    caret_visible: bool,
    handover_offered: bool,
    handover_models: &[AgentModel],
    answering: bool,
) -> i32 {
    render_draft_limited(
        canvas,
        sidebar,
        width,
        height,
        font,
        chat,
        dragged_rows,
        placeholder,
        focused,
        caret_visible,
        handover_offered,
        handover_models,
        answering,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_draft_limited(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    width: i32,
    height: i32,
    font: &Font,
    chat: &Chat,
    dragged_rows: i32,
    placeholder: &str,
    focused: bool,
    caret_visible: bool,
    handover_offered: bool,
    handover_models: &[AgentModel],
    answering: bool,
    field_limit: Option<i32>,
) -> i32 {
    let content_left = sidebar;
    let content_width = width.saturating_sub(content_left);
    // The field is as tall as the draft written in it, or as the person
    // dragged it, up to the rows it scrolls beyond, and everything standing
    // above it moves with its top.
    chat.draft_scale.set(canvas.scale);
    let limit = field_limit
        .unwrap_or_else(|| {
            crate::message_field_room(sidebar, width as u32, height, chat.agent.is_mixed())
        })
        .max(1);
    let geometry =
        chat.message_field_layout_with_rows(font, sidebar, width, limit.min(PICTURE_ROWS));
    let lines = &geometry.lines;
    let line_rows = &geometry.rows;
    let rows = crate::message_field_rows_for_height(
        sidebar,
        width as u32,
        if geometry.loading || geometry.expanded {
            &[INPUT_MAX_ROWS]
        } else {
            line_rows
        },
        dragged_rows,
        height,
        chat.agent.is_mixed(),
    )
    .min(limit);
    let input_top = message_field_top(height, rows);
    // A mixed chat's handover row stands inside the same band as the message
    // field, so the band starts above the row rather than above the field.
    let band_top = if chat.agent.is_mixed() {
        handover_row_top(height, rows).saturating_sub(INPUT_BAND_MARGIN)
    } else {
        input_top.saturating_sub(INPUT_BAND_MARGIN)
    };
    let theme = mutator_theme();
    let palette = &theme.palette().transcript;
    let field_text_color = theme.color(palette.message_field_text);
    let field_text_size = theme.text(theme.typography().transcript.message_field);
    let field_text_baseline = theme.metric(theme.spacing().transcript.input_text_baseline);
    fill_rect(
        canvas,
        content_left,
        band_top,
        content_width,
        height.saturating_sub(band_top),
        theme.color(palette.message_field_band),
    );
    if chat.agent.is_mixed() {
        render_handover_row(
            canvas,
            sidebar,
            width,
            height,
            font,
            chat,
            rows,
            handover_offered,
            handover_models,
        );
    }
    let field = message_field_area(sidebar, width, height, rows);
    // A field writing a question's answer is ringed in the colour the
    // question card above it is marked with, so the two read as one place.
    skins::on(canvas).field(
        field,
        &looks::message_field(
            focused,
            answering.then(|| theme.color(palette.answer_field_ring)),
        ),
        State::REST.focused(focused),
    );
    let marks = looks::field_marks();
    let text_left = content_left + INPUT_TEXT_LEFT;
    let text_top = message_field_text_top(height, rows);
    // Keeps the wheel scroll offset while the caret stays visible, otherwise scrolls to keep the
    // caret in view.
    // Empty drafts show the placeholder while keeping the caret on column 0 of the typed text.
    let first = message_field_first_line(chat.input_scroll, line_rows, rows);
    if chat.input.text().is_empty() {
        crate::frontend::international::record_row(crate::frontend::international::RowPaint {
            source_ptr: chat.input.text().as_ptr() as usize,
            editor_id: std::ptr::from_ref(&chat.input) as usize,
            source: 0..0,
            area: Area {
                x: text_left,
                y: text_top,
                width: input_text_width(sidebar, width),
                height: input_line_height(),
            },
            left: text_left,
            baseline: text_top + field_text_baseline,
            size: field_text_size,
            color: field_text_color,
            wrapped: true,
            line_height: input_line_height(),
            layout: None,
        });
        // A field narrower than its placeholder ends it at the last whole
        // word that fits, rather than letting it run past the field's edge.
        draw_text(
            canvas,
            font,
            text_left,
            text_top + field_text_baseline,
            &crate::fit_text_prefix_at_word(
                font,
                placeholder,
                input_text_width(sidebar, width),
                field_text_size,
            ),
            field_text_size,
            theme.color(palette.message_field_placeholder),
        );
    } else {
        let selection = chat.input.selection();
        for (index, line) in lines.iter().enumerate().skip(first) {
            let standing = geometry.rows_above(first, index);
            let height = line_rows.get(index).copied().unwrap_or(1).max(1);
            if standing + height > rows {
                break;
            }
            let row_top = text_top + standing * input_line_height();
            if let Some(selection) = selection.as_ref() {
                if let Some(x) = geometry.selected_line_break(index, selection) {
                    skins::on(canvas).field_selection(
                        Area {
                            x: text_left + x.round() as i32,
                            y: row_top,
                            width: line_break_mark_width(field_text_size),
                            height: height * input_line_height(),
                        },
                        &marks,
                    );
                }
                let visible = selection.start.max(line.start)..selection.end.min(line.end);
                if visible.start < visible.end {
                    let spans = geometry
                        .shaped_line(line)
                        .map(|layout| {
                            layout.selection_rectangles(
                                visible.start - line.start..visible.end - line.start,
                            )
                        })
                        .unwrap_or_else(|| {
                            vec![seeddesk_ui::text_layout::SelectionRectangle {
                                x: geometry.width(line, visible.start),
                                width: (geometry.column(visible.end)
                                    - geometry.column(visible.start))
                                    as f32,
                                ..Default::default()
                            }]
                        });
                    for span in spans {
                        skins::on(canvas).field_selection(
                            Area {
                                x: text_left + span.x.round() as i32,
                                y: row_top,
                                width: span.width.ceil() as i32,
                                height: height * input_line_height(),
                            },
                            &marks,
                        );
                    }
                }
            }
            draw_cached_draft_line(
                canvas,
                font,
                text_left,
                text_left,
                sidebar + input_text_width(sidebar, width) + INPUT_TEXT_LEFT,
                row_top,
                height,
                &geometry,
                chat.input.text(),
                line,
                &chat.pictures,
                &chat.draft_paint_pending,
                &chat.draft_paint_failed,
                CachedFieldText {
                    editor_id: std::ptr::from_ref(&chat.input) as usize,
                    size: field_text_size,
                    line_height: input_line_height(),
                    baseline: field_text_baseline,
                    color: field_text_color,
                },
            );
        }
    }
    if caret_visible && !lines.is_empty() {
        let line = geometry.caret_line(chat.input.caret_position());
        // The caret is drawn only while the field is showing the line it
        // stands on, which the wheel is free to scroll away from.
        let standing = (line >= first).then(|| geometry.rows_above(first, line));
        let height = line_rows.get(line).copied().unwrap_or(1).max(1);
        if let Some(standing) = standing.filter(|standing| standing + height <= rows) {
            skins::on(canvas).field_caret(
                Area {
                    x: text_left
                        + geometry
                            .caret_x(&lines[line], chat.input.caret_position())
                            .round() as i32,
                    // A line carrying a picture is written along its last
                    // row, so the caret stands there too rather than beside
                    // the picture's top edge.
                    y: text_top + (standing + height - 1) * input_line_height(),
                    width: caret_width(),
                    height: caret_height(),
                },
                &marks,
            );
        }
    }
    if geometry.loading
        || geometry.failed
        || chat.draft_paint_pending.get()
        || chat.draft_paint_failed.get()
    {
        draw_text(
            canvas,
            font,
            text_left,
            field.y + field.height - 4,
            if geometry.failed || chat.draft_paint_failed.get() {
                crate::ui::view::panels_localization::text("draft.layout_failed")
            } else {
                crate::ui::view::panels_localization::text("draft.layout_pending")
            },
            theme.text(LAYOUT_NOTE_SIZE),
            theme.color(palette.layout_note),
        );
    }
    draw_scrollbar(
        canvas,
        message_field_scrollbar(field, &geometry, rows, first),
    );
    rows
}
