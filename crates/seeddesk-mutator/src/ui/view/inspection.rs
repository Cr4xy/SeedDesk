use super::*;

pub(crate) fn widget_region(area: Area) -> WidgetRegion {
    WidgetRegion::logical(WidgetRect {
        x: area.x,
        y: area.y,
        width: area.width.max(1),
        height: area.height.max(1),
    })
}

pub(crate) fn mutator_widget_node(
    label: impl Into<String>,
    role: &str,
    interactive: bool,
    area: Area,
    sources: Vec<WidgetSource>,
) -> WidgetNode {
    // Protocol rejects the entire inspection inventory if any node label violates length or
    // control-char bounds.
    let label = label.into();
    WidgetNode {
        label: bounded_widget_text_label(&label, role),
        role: role.to_owned(),
        interactive,
        sources,
        region: widget_region(area),
    }
}

/// Sanitize user-chosen text for the Point at... protocol, which rejects control characters and
/// unbounded labels, replacing controls and truncating with an ellipsis.
pub(crate) fn bounded_widget_text_label(text: &str, fallback: &str) -> String {
    let mut characters = text.chars();
    let mut label = String::new();
    for _ in 0..MAX_WIDGET_LABEL_CHARS {
        let Some(character) = characters.next() else {
            break;
        };
        label.push(if character.is_control() {
            char::REPLACEMENT_CHARACTER
        } else {
            character
        });
    }
    if characters.next().is_some() {
        label.pop();
        label.push('…');
    }
    if label.is_empty() {
        fallback.to_owned()
    } else {
        label
    }
}

pub(crate) fn header_worktree_path_text_source() -> WidgetSource {
    widget_source!(Definition)
}

pub(crate) fn header_worktree_path_text_hit_source() -> WidgetSource {
    widget_source!(HitTest)
}

/// Describe only the fitted worktree-path glyphs under `position`, rather
/// than the larger forgiving link band that surrounds them. This is the leaf
/// Point at... reports beneath the actionable worktree link.
#[cfg(test)]
pub(crate) fn worktree_path_text_widget_node(
    font: &Font,
    path: &str,
    area: Area,
    position: (f64, f64),
) -> Option<WidgetNode> {
    let line = FittedPathLine::of(font, path, area.width, header_worktree_path_size());
    fitted_worktree_path_text_widget_node(font, path, area, position, &line)
}

pub(crate) fn fitted_worktree_path_text_widget_node(
    font: &Font,
    path: &str,
    mut area: Area,
    position: (f64, f64),
    line: &FittedPathLine,
) -> Option<WidgetNode> {
    if line.drawn.is_empty() {
        return None;
    }
    area.width = (text_width(font, &line.drawn, header_worktree_path_size()).ceil() as i32)
        .clamp(1, area.width.max(1));
    area.contains(position.0, position.1).then(|| {
        mutator_widget_node(
            bounded_widget_text_label(path, "Worktree path text"),
            "text",
            true,
            area,
            vec![
                header_worktree_path_text_source(),
                header_worktree_path_draw_source(),
                header_worktree_path_text_hit_source(),
            ],
        )
    })
}

/// Pre-validate against the broker contract so transient layout mismatches fall back instead of
/// causing a fatal Wayland protocol error.
pub(crate) fn encode_widget_inspection_payload(
    payload: &WidgetInspectionPayload,
    position: (f64, f64),
) -> Result<String> {
    validate_widget_payload(
        payload,
        WidgetPoint {
            x: position.0,
            y: position.1,
        },
    )
    .context("validate the Mutator widget inspection")?;
    serde_json::to_string(payload).context("encode the Mutator widget inspection")
}

/// The usage panel has no clickable controls, so inspection derives panel and backend-row nodes
/// from paint geometry rather than hit-testing; without them, Point at... would stop at the
/// sidebar.
#[cfg(test)]
pub(crate) fn usage_widget_nodes(
    sidebar: i32,
    height: u32,
    position: (f64, f64),
) -> Vec<WidgetNode> {
    usage_widget_nodes_for_rows(
        sidebar,
        height,
        position,
        &crate::usage_rows(&crate::UsageReading::Pending, 0),
        true,
    )
}

pub(crate) fn usage_widget_nodes_for_rows(
    sidebar: i32,
    height: u32,
    position: (f64, f64),
    rows: &[UsageRow],
    maintainer: bool,
) -> Vec<WidgetNode> {
    let panel = usage_panel_area_for_rows(sidebar, height, rows.len(), maintainer);
    if !panel.contains(position.0, position.1) {
        return Vec::new();
    }
    let mut nodes = vec![mutator_widget_node(
        "Subscription usage",
        "panel",
        false,
        panel,
        vec![usage_panel_source(), usage_panel_draw_source()],
    )];
    if let Some((index, area)) = usage_row_index_at(panel, position, rows.len()) {
        let name = match SecurityBadge::of(rows[index].security.as_ref()) {
            Some(badge) => format!("{} usage · {}", rows[index].heading(), badge.spoken()),
            None => format!("{} usage", rows[index].heading()),
        };
        nodes.push(mutator_widget_node(
            name,
            "meter",
            false,
            area,
            vec![usage_row_source(), usage_row_draw_source()],
        ));
    }
    nodes
}

fn transcript_time_draw_source() -> WidgetSource {
    widget_source!(Draw)
}

fn transcript_time_source() -> WidgetSource {
    widget_source!(Definition)
}

fn transcript_speaker_draw_source() -> WidgetSource {
    widget_source!(Draw)
}

fn transcript_speaker_source() -> WidgetSource {
    widget_source!(Definition)
}

fn transcript_message_draw_source() -> WidgetSource {
    widget_source!(Draw)
}

fn transcript_message_source() -> WidgetSource {
    widget_source!(Definition)
}

fn transcript_document_hit_source() -> WidgetSource {
    widget_source!(HitTest)
}

fn transcript_document_draw_source() -> WidgetSource {
    widget_source!(Draw)
}

fn transcript_document_source() -> WidgetSource {
    widget_source!(Definition)
}

/// Whether `position` sits on the speaker name or the time in the row above
/// `block`'s bubble. The row itself belongs to the message; only the glyphs
/// of each reading are named as levels of their own.
#[allow(clippy::too_many_arguments)]
pub(crate) fn transcript_chrome_at(
    font: &Font,
    chat: &Chat,
    block: &MessageBlock,
    sidebar: i32,
    width: i32,
    top: i32,
    today: Option<CivilTime>,
    position: (f64, f64),
) -> Option<TranscriptChrome> {
    let label_row = Area {
        x: bubble_left(sidebar, width, block),
        y: top,
        width: block.bubble_width.max(1),
        height: bubble_block_drop().max(1),
    };
    if !label_row.contains(position.0, position.1) {
        return None;
    }
    let on_reader_side = block.message.speaker.addresses_the_agent();
    let x = bubble_left(sidebar, width, block);
    let speaker = message_speaker_label(chat, &block.message, block.standing);
    let speaker_width = text_width(font, &speaker, message_label_size())
        .ceil()
        .max(1.0) as i32;
    let speaker_x = if on_reader_side {
        x + block.bubble_width - speaker_width
    } else {
        x
    };
    let speaker_area = Area {
        x: speaker_x,
        y: top,
        width: speaker_width,
        height: bubble_block_drop().max(1),
    };
    if speaker_area.contains(position.0, position.1) {
        return Some(TranscriptChrome::Speaker {
            label: speaker,
            area: speaker_area,
        });
    }
    let time = today
        .zip(block.message.at_unix_ms.and_then(local_civil_time))
        .map(|(today, at)| message_time_label(at, today))?;
    let time_width = text_width(font, &time, message_label_size())
        .ceil()
        .max(1.0) as i32;
    let time_x = if on_reader_side {
        speaker_x - MESSAGE_LABEL_GAP - time_width
    } else {
        speaker_x + speaker_width + MESSAGE_LABEL_GAP
    };
    let time_area = Area {
        x: time_x,
        y: top,
        width: time_width,
        height: bubble_block_drop().max(1),
    };
    time_area
        .contains(position.0, position.1)
        .then_some(TranscriptChrome::Time {
            label: time,
            area: time_area,
        })
}

pub(crate) fn message_block_area(sidebar: i32, width: i32, block: &MessageBlock, top: i32) -> Area {
    Area {
        x: bubble_left(sidebar, width, block),
        y: top,
        width: block.bubble_width.max(1),
        height: block.block_height.max(1),
    }
}

/// The message block under `position`, and whether that point sits on the
/// speaker name or the time beside it.
#[allow(clippy::too_many_arguments)]
fn transcript_message_detail_at(
    font: &Font,
    chat: &Chat,
    sidebar: i32,
    width: i32,
    height: i32,
    content_top: i32,
    thinking: bool,
    background_tasks: Option<BackgroundTasksBlock>,
    rows: i32,
    scale: f32,
    position: (f64, f64),
) -> Option<TranscriptMessageDetail> {
    let layout = layout_transcript(
        font,
        chat,
        sidebar,
        width,
        height,
        content_top,
        thinking,
        background_tasks,
        rows,
        scale,
    );
    let offset_from_end = layout.offset_from_end(chat.scroll);
    let today = local_civil_time(now_unix_ms());
    for (index, top) in layout.visible_blocks(offset_from_end) {
        let Some(block) = layout.blocks.get(index) else {
            continue;
        };
        let message = message_block_area(sidebar, width, block, top);
        if !message.contains(position.0, position.1) {
            continue;
        }
        let speaker = message_speaker_label(chat, &block.message, block.standing);
        let chrome = transcript_chrome_at(font, chat, block, sidebar, width, top, today, position);
        return Some(TranscriptMessageDetail {
            speaker,
            message,
            chrome,
        });
    }
    None
}

/// Every message the transcript shows now: the box its bubble and label row
/// stand in, and its whole text, which a screen reader reads where Point
/// at... names the bubble only by who wrote it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn transcript_visible_messages(
    font: &Font,
    chat: &Chat,
    sidebar: i32,
    width: i32,
    height: i32,
    content_top: i32,
    thinking: bool,
    background_tasks: Option<BackgroundTasksBlock>,
    rows: i32,
    scale: f32,
) -> Vec<(Area, String)> {
    let layout = layout_transcript(
        font,
        chat,
        sidebar,
        width,
        height,
        content_top,
        thinking,
        background_tasks,
        rows,
        scale,
    );
    let offset_from_end = layout.offset_from_end(chat.scroll);
    layout
        .visible_blocks(offset_from_end)
        .filter_map(|(index, top)| {
            let block = layout.blocks.get(index)?;
            Some((
                message_block_area(sidebar, width, block, top),
                block.message.text.clone(),
            ))
        })
        .collect()
}

struct TranscriptMessageDetail {
    speaker: String,
    message: Area,
    chrome: Option<TranscriptChrome>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TranscriptChrome {
    Speaker { label: String, area: Area },
    Time { label: String, area: Area },
}

/// The conversation under `position` as levels Point at... can name.
///
/// The band is always the first level while the pointer is inside it. A message
/// the pointer rests on is next, and the speaker name or time in the row above
/// that bubble is last when the pointer is on one of those glyphs. Painting and
/// this helper share one layout and the same speaker/time strings, so the
/// pointed-at reading is exactly what the bubble drew.
#[allow(clippy::too_many_arguments)]
pub(crate) fn transcript_inspection_nodes(
    font: &Font,
    chat: &Chat,
    sidebar: i32,
    width: i32,
    height: i32,
    content_top: i32,
    thinking: bool,
    background_tasks: Option<BackgroundTasksBlock>,
    rows: i32,
    scale: f32,
    band: Area,
    position: (f64, f64),
) -> Vec<WidgetNode> {
    let mut nodes = vec![mutator_widget_node(
        "Conversation transcript",
        "document",
        true,
        band,
        vec![
            transcript_document_source(),
            transcript_document_draw_source(),
            transcript_document_hit_source(),
        ],
    )];
    let Some(detail) = transcript_message_detail_at(
        font,
        chat,
        sidebar,
        width,
        height,
        content_top,
        thinking,
        background_tasks,
        rows,
        scale,
        position,
    ) else {
        return nodes;
    };
    nodes.push(mutator_widget_node(
        format!("Message from {}", detail.speaker),
        "article",
        true,
        detail.message,
        vec![
            transcript_message_source(),
            transcript_message_draw_source(),
        ],
    ));
    match detail.chrome {
        Some(TranscriptChrome::Speaker { label, area }) => nodes.push(mutator_widget_node(
            label,
            "text",
            false,
            area,
            vec![
                transcript_speaker_source(),
                transcript_speaker_draw_source(),
            ],
        )),
        Some(TranscriptChrome::Time { label, area }) => nodes.push(mutator_widget_node(
            label,
            "text",
            false,
            area,
            vec![transcript_time_source(), transcript_time_draw_source()],
        )),
        None => {}
    }
    nodes
}

fn usage_panel_source() -> WidgetSource {
    widget_source!(Definition)
}

fn usage_row_source() -> WidgetSource {
    widget_source!(Definition)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    #[test]
    fn point_at_names_the_worktree_glyphs_as_interactive_text() {
        let font = test_font();
        let area = Area {
            x: 40,
            y: 100,
            width: 300,
            height: header_worktree_path_hit_height(),
        };
        let path = "/tmp/point-at-this-path";
        let node = worktree_path_text_widget_node(
            &font,
            path,
            area,
            (f64::from(area.x + 1), f64::from(area.y + 1)),
        )
        .expect("the pointer is over the path's first glyph");
        assert_eq!(node.label, path);
        assert_eq!(node.role, "text");
        assert!(node.interactive, "the text supports selection");
        assert_eq!(
            node.sources
                .iter()
                .map(|source| source.purpose)
                .collect::<Vec<_>>(),
            vec![
                WidgetSourcePurpose::Definition,
                WidgetSourcePurpose::Draw,
                WidgetSourcePurpose::HitTest,
            ],
            "Point at exposes where the path is defined, drawn, and mapped to characters"
        );
        assert!(node.region.contains(WidgetPoint {
            x: f64::from(area.x + 1),
            y: f64::from(area.y + 1),
        }));
        assert!(
            worktree_path_text_widget_node(
                &font,
                path,
                area,
                (f64::from(area.x + area.width - 1), f64::from(area.y + 1)),
            )
            .is_none(),
            "blank room in the link band must not pretend to be text"
        );
    }

    #[test]
    fn point_at_bounds_and_sanitizes_a_visible_path_label() {
        let visible = format!("/tmp/line\n{}", "x".repeat(MAX_WIDGET_LABEL_CHARS * 2));
        let label = bounded_widget_text_label(&visible, "Worktree path text");
        assert_eq!(label.chars().count(), MAX_WIDGET_LABEL_CHARS);
        assert!(label.contains(char::REPLACEMENT_CHARACTER));
        assert!(label.ends_with('…'));
        assert!(!label.chars().any(char::is_control));
    }
}
