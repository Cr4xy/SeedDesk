use super::super::{
    code::*, hit_test::*, layout::build::*, layout::inlays::*, layout::model::*, style::*,
    support::*, templates::*,
};
use super::{markdown::*, media::*};
use crate::ui::skins::{self, looks};
use seeddesk_ui::appearance::skin::State;

/// Draw one laid-out message block using the source-byte and pixel geometry
/// shared by selection, find, links, code controls, and rich-item hit-testing.
#[allow(clippy::too_many_arguments)]
pub(in crate::ui::transcript) fn draw_message_block(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    width: i32,
    font: &Font,
    chat: &Chat,
    index: usize,
    y: i32,
    block: &MessageBlock,
    line_start: usize,
    today: Option<CivilTime>,
    hovered_inlay: Option<TranscriptInlayKey>,
    code_copy: CodeCopyView<'_>,
    find: Option<&TranscriptFind>,
    clip_top: i32,
    clip_bottom: i32,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().transcript;
    let window_background = theme.color(theme.palette().window.background);
    let label_size = theme.text(theme.typography().transcript.message_label);
    let button_size = theme.text(theme.typography().transcript.message_button);
    let instruction_accent = theme.color(palette.instruction_accent);
    let (bubble_width, bubble_height) = (block.bubble_width, block.bubble_height);
    let is_user = block.message.speaker == Speaker::User;
    let is_system = block.message.speaker == Speaker::System;
    let is_failure = block.message.speaker == Speaker::Failure;
    let is_instruction = block.message.speaker == Speaker::Instruction;
    let gate = gate_bubble_kind(&block.message);
    let progress = is_progress_line(&block.message).then(|| {
        mix_color(
            chat.progress_accent(&block.message),
            window_background,
            PROGRESS_ACCENT_FADE,
        )
    });
    let on_reader_side = block.message.speaker.addresses_the_agent();
    // Unsaid messages (held or prepared) fade into the window background while preserving their
    // exact final sent layout position.
    let fade = |color: Color, fraction: f32| {
        if block.standing.unsaid() {
            mix_color(color, window_background, fraction)
        } else {
            color
        }
    };
    let x = bubble_left(sidebar, width, block);
    let label = message_speaker_label(chat, &block.message, block.standing);
    let label_width = text_width(font, &label, label_size).ceil() as i32;
    let label_x = if on_reader_side {
        x + bubble_width - label_width
    } else {
        x
    };
    draw_text_clipped(
        canvas,
        font,
        label_x,
        y + 13,
        &label,
        label_size,
        fade(
            if is_user {
                theme.color(palette.user_label)
            } else if is_failure {
                failure_accent_color()
            } else if let Some(gate) = gate {
                gate.palette().1
            } else if let Some(accent) = progress {
                accent
            } else if is_system {
                theme.color(palette.system_label)
            } else if is_instruction {
                instruction_accent
            } else {
                chat.message_accent(&block.message)
            },
            PREPARED_TEXT_FADE,
        ),
        clip_top,
        clip_bottom,
    );
    // The speaker's name hugs the outer edge of its own bubble and the
    // time stands just inboard of it, so both sides of the conversation
    // read the same way out from the middle of the window.
    if let Some(time) = today
        .zip(block.message.at_unix_ms.and_then(local_civil_time))
        .map(|(today, at)| message_time_label(at, today))
    {
        let time_x = if on_reader_side {
            label_x - MESSAGE_LABEL_GAP - text_width(font, &time, label_size).ceil() as i32
        } else {
            label_x + label_width + MESSAGE_LABEL_GAP
        };
        draw_text_clipped(
            canvas,
            font,
            time_x,
            y + 13,
            &time,
            label_size,
            theme.color(palette.message_time),
            clip_top,
            clip_bottom,
        );
    }
    let bubble_y = y + bubble_block_drop();
    let color = fade(
        if is_user {
            theme.color(palette.user_bubble)
        } else if is_failure {
            failure_bubble_color()
        } else if let Some(gate) = gate {
            gate.palette().0
        } else if progress.is_some() {
            // Nothing is filled behind a progress line; its text, code and
            // quotes are drawn against the window itself.
            window_background
        } else if is_system {
            theme.color(palette.system_bubble)
        } else if is_instruction {
            theme.color(palette.instruction_bubble)
        } else {
            theme.color(palette.answer_bubble)
        },
        PREPARED_BUBBLE_FADE,
    );
    if let Some(accent) = progress {
        let text_height = block
            .line_offsets
            .last()
            .copied()
            .unwrap_or(0)
            .saturating_add(block.lines.last().map_or(0, |line| line.height));
        rounded_rect_clipped(
            canvas,
            x + PROGRESS_RULE_INSET,
            bubble_y + bubble_text_top(),
            quote_bar_width(),
            text_height.max(1),
            0,
            accent,
            clip_top,
            clip_bottom,
        );
    } else {
        // Only Mutator instructions render outlined: placed on the reader side without user violet
        // or answer fill.
        // The outline stays inside the text inset so line wrapping matches every other bubble.
        let outline = is_instruction.then(|| fade(instruction_accent, PREPARED_BUBBLE_FADE));
        skins::on(canvas)
            .font(font)
            .rows(clip_top, clip_bottom)
            .chat_bubble(
                Area {
                    x,
                    y: bubble_y,
                    width: bubble_width,
                    height: bubble_height,
                },
                &looks::chat_bubble(color, outline),
                State::REST,
            );
    }
    let text_fade = if block.standing.unsaid() {
        PREPARED_TEXT_FADE
    } else if progress.is_some() {
        PROGRESS_TEXT_FADE
    } else {
        0.0
    };
    let text_left = x + bubble_text_inset();
    for line_index in block.visible_line_range(bubble_y, clip_top, clip_bottom) {
        let line = &block.lines[line_index];
        let line_top = block.line_top(bubble_y, line_index);
        draw_line_background(
            canvas,
            font,
            line,
            &block.inlays,
            text_left,
            line_top,
            color,
            clip_top,
            clip_bottom,
        );
        // A rich item's mark is measured as the item drawn in its place,
        // so a selection swept across a bubble covers the picture and the
        // badge it visibly runs over exactly as it covers the words.
        let measure =
            |text: &str| message_text_width(font.for_line(line), &block.inlays, text, line.size);
        // Each mark carries an edge along its foot, which marks it wherever
        // its band cannot stand apart from the bubble it is drawn over.
        // A block's bar stands in the rows above its first line, which no
        // mark on that line reaches into.
        let (mark_top, mark_height) = (line_top + line.head(), line.height - line.head());
        let mark =
            |canvas: &mut Canvas<'_>, range: Range<usize>, color, (edge, tall): (Color, i32)| {
                let rectangles = line
                    .shaped
                    .as_ref()
                    .map(|layout| layout.selection_rectangles(range.clone()))
                    .unwrap_or_else(|| {
                        let start = line.column_at(range.start, measure);
                        let end = line.column_at(range.end, measure);
                        vec![seeddesk_ui::text_layout::SelectionRectangle {
                            x: start,
                            width: end - start,
                            ..Default::default()
                        }]
                    });
                for rectangle in rectangles {
                    let start = rectangle.x;
                    let x = text_left + start.round() as i32;
                    let width = rectangle.width.ceil() as i32;
                    rounded_rect_clipped(
                        canvas,
                        x,
                        mark_top,
                        width,
                        mark_height,
                        0,
                        color,
                        clip_top,
                        clip_bottom,
                    );
                    let tall = tall.min(mark_height);
                    rounded_rect_clipped(
                        canvas,
                        x,
                        line_top + line.height - tall,
                        width,
                        tall,
                        0,
                        edge,
                        clip_top,
                        clip_bottom,
                    );
                }
            };
        if let Some(range) = chat
            .selection
            .and_then(|selection| selection.line_range(line_start + line_index, &line.text))
        {
            if !range.is_empty() {
                mark(
                    canvas,
                    range,
                    selection_color(),
                    (selection_edge_color(), SELECTION_EDGE),
                );
            }
        }
        // What the search found is marked over a selection rather than
        // under it: both can stand on one line at once, and the match the
        // reader was taken to is the one they are looking for there.
        if let Some(found_in) = find {
            let current = found_in.current();
            let match_color = theme.color(palette.find_match);
            let current_match_color = theme.color(palette.find_current_match);
            let match_edge_color = fade(theme.color(palette.find_match_edge), PREPARED_BUBBLE_FADE);
            for at in matches_in_line(&found_in.matches, line_start + line_index) {
                let Some(found) = found_in.matches.get(at) else {
                    continue;
                };
                mark(
                    canvas,
                    found.start..found.end,
                    fade(
                        if current == Some(at) {
                            current_match_color
                        } else {
                            match_color
                        },
                        PREPARED_BUBBLE_FADE,
                    ),
                    (match_edge_color, find_match_edge(current == Some(at))),
                );
            }
        }
        let paint = chat.markdown_cache.borrow_mut().active.paint(
            line,
            Area {
                x: -text_left,
                y: clip_top - line_top - line.baseline,
                width,
                height: clip_bottom - clip_top,
            },
            canvas.scale,
        );
        for run in &line.runs {
            for_each_run_piece(font, line, run, &block.inlays, |x, range| {
                draw_message_run(
                    canvas,
                    font,
                    text_left + x,
                    line_top,
                    line,
                    &markdown::Run {
                        range,
                        ..run.clone()
                    },
                    color,
                    text_fade,
                    clip_top,
                    clip_bottom,
                    paint.as_deref(),
                );
            });
        }
    }
    // Renders inline attachments and pointed-widget badges on their row; their placeholder marks
    // draw no glyphs, so this pass is all that appears.
    let shown = block.visible_line_range(bubble_y, clip_top, clip_bottom);
    let first_inlay = block
        .inlays
        .partition_point(|inlay| inlay.line < shown.start);
    let last_inlay = block.inlays.partition_point(|inlay| inlay.line < shown.end);
    for (visible_index, inlay) in block.inlays[first_inlay..last_inlay].iter().enumerate() {
        let inlay_index = first_inlay.saturating_add(visible_index);
        let area = inlay_area(block, inlay, bubble_y, text_left);
        match &inlay.kind {
            MessageInlayKind::Picture(picture) => {
                if hovered_inlay
                    == Some(TranscriptInlayKey {
                        block: index,
                        inlay: inlay_index,
                    })
                {
                    rounded_rect_clipped(
                        canvas,
                        area.x - 2,
                        area.y - 2,
                        area.width + 4,
                        area.height + 4,
                        theme.shape().transcript.picture_hover,
                        theme.color(palette.picture_hover),
                        clip_top,
                        clip_bottom,
                    );
                }
                draw_picture_thumbnail(
                    canvas,
                    area.x,
                    area.y,
                    area.width,
                    area.height,
                    &picture.image,
                    clip_top,
                    clip_bottom,
                );
            }
            MessageInlayKind::Video(picture) => draw_video_thumbnail(
                canvas,
                area.x,
                area.y,
                area.width,
                area.height,
                &picture.image,
                clip_top,
                clip_bottom,
            ),
            MessageInlayKind::Widget { label } => draw_widget_badge(
                canvas,
                font,
                area.x,
                area.y,
                area.width,
                area.height,
                label,
                clip_top,
                clip_bottom,
            ),
        }
    }
    for panel in code_panels(block, bubble_y, text_left, clip_top, clip_bottom) {
        let Some(bar) = panel.bar else {
            continue;
        };
        let copy = (!transcript_in_pane()).then(|| CodeCopyState {
            hovered: code_copy.hovered.is_some_and(|hovered| {
                hovered.control
                    && hovered.block.block == index
                    && hovered.block.source == panel.code.start
            }),
            holding: code_copy.clipboard.is_some_and(|clipboard| {
                block.message.text.get(panel.code.clone()) == Some(clipboard)
            }),
        });
        draw_code_bar(
            canvas,
            font,
            bar,
            &panel.fence,
            color,
            text_fade,
            copy,
            clip_top,
            clip_bottom,
        );
    }
    if block.shortened {
        let area = open_message_button_area(sidebar, width, block, bubble_y);
        skins::on(canvas).rows(clip_top, clip_bottom).button(
            area,
            &looks::transcript::open_message(area.height / 2),
            State::REST,
        );
        draw_text_clipped(
            canvas,
            font,
            area.x + 14,
            area.y + 18,
            &fit_text_prefix(
                font,
                open_message_button_label(),
                area.width - 14,
                button_size,
            ),
            button_size,
            theme.color(palette.open_message_text),
            clip_top,
            clip_bottom,
        );
    }
    if block.offers_template {
        let area = save_template_button_area(sidebar, width, block, bubble_y);
        skins::on(canvas).rows(clip_top, clip_bottom).button(
            area,
            &looks::transcript::save_template(area.height / 2),
            State::REST,
        );
        draw_text_clipped(
            canvas,
            font,
            area.x + 13,
            area.y + 18,
            &fit_text_prefix(
                font,
                crate::ui::view::panels_localization::text("p0663"),
                area.width - 13,
                button_size,
            ),
            button_size,
            theme.color(palette.save_template_text),
            clip_top,
            clip_bottom,
        );
    }
    if transcript_in_pane() {
        return;
    }
    let panel_text = crate::ui::view::panels_localization::text;
    let controls = match block.standing {
        MessageStanding::Queued => vec![(
            queued_delete_button_area(sidebar, width, block, bubble_y),
            panel_text("p0514"),
        )],
        // Once the opening is on its way its messages can no longer be taken
        // back, and the room their controls had stays as it was.
        MessageStanding::Prepared if chat.opening_awaits_start() => {
            let [edit, delete] = prepared_message_button_areas(sidebar, width, block, bubble_y);
            vec![
                (edit, panel_text("prepared.edit")),
                (delete, panel_text("p0514")),
            ]
        }
        MessageStanding::Prepared | MessageStanding::Recorded => return,
    };
    // The message is faded because it is not said yet. Its controls act, so
    // they stand in their own colours, which read at every contrast.
    for (area, label) in controls {
        skins::on(canvas).rows(clip_top, clip_bottom).button(
            area,
            &looks::transcript::delete_queued(theme.color(palette.delete_queued), area.height / 2),
            State::REST,
        );
        let label = fit_text_prefix(font, label, area.width - 8, button_size);
        let label_width = text_width(font, &label, button_size).ceil() as i32;
        draw_text_clipped(
            canvas,
            font,
            area.x + (area.width - label_width) / 2,
            area.y + 18,
            &label,
            button_size,
            theme.color(palette.delete_queued_text),
            clip_top,
            clip_bottom,
        );
    }
}
