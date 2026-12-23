use super::super::{layout::inlays::*, layout::model::*, style::*, support::*};

pub(crate) fn transcript_mark_card(
    font: &Font,
    sidebar: i32,
    width: i32,
    height: i32,
    mark: TranscriptMark,
    heading: &str,
    lines: &[String],
) -> Area {
    let (left, widest) = transcript_mark_card_room(sidebar, width);
    let content = lines
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(heading))
        .fold(1, |content: i32, line| {
            content.max(text_width(font, line, hover_card_text_size()).ceil() as i32)
        });
    let card_width = content
        .saturating_add(HOVER_CARD_PADDING * 2)
        .clamp(HOVER_CARD_PADDING * 2 + 2, widest);
    let card_height = HOVER_CARD_PADDING * 2
        + hover_card_heading_height()
        + i32::try_from(lines.len()).unwrap_or(1).max(1) * hover_card_line_height();
    Area {
        x: left,
        y: (mark.y - card_height / 2)
            .min(height.saturating_sub(HOVER_CARD_MARGIN + card_height))
            .max(HOVER_CARD_MARGIN),
        width: card_width,
        height: card_height,
    }
}

/// Re-wraps already laid-out lines (markdown stripped) and cuts to the 6-row card limit, dropping
/// blank lines.
/// Rich item marks expand to their label (picture, video, widget) so attachment-only messages do
/// not read as empty.
pub(crate) fn transcript_mark_card_lines(
    font: &Font,
    block: &MessageBlock,
    room: i32,
) -> Vec<String> {
    let mut written = Vec::new();
    let mut more = false;
    for line in block.lines.iter() {
        let mut text = String::new();
        for at in line.text.chars() {
            match message_inlay_at_mark(&block.inlays, at).map(|inlay| &inlay.kind) {
                Some(MessageInlayKind::Picture(_)) => text.push_str(transcript_mark_card_picture()),
                Some(MessageInlayKind::Video(_)) => text.push_str(
                    crate::ui::view::panels_localization::text("transcript.video"),
                ),
                Some(MessageInlayKind::Widget { label }) => {
                    text.push('[');
                    text.push_str(label);
                    text.push(']');
                }
                None => text.push(at),
            }
        }
        if text.trim().is_empty() {
            continue;
        }
        // One line past the card's own rows is enough to know there is more:
        // the card is narrower than the bubble, so every laid-out line is
        // worth at least one line of the card.
        if written.len() > TRANSCRIPT_MARK_CARD_LINES {
            more = true;
            break;
        }
        written.push(text);
    }
    let mut lines = wrap_text(font, &written.join("\n"), room, hover_card_text_size());
    more |= lines.len() > TRANSCRIPT_MARK_CARD_LINES;
    lines.truncate(TRANSCRIPT_MARK_CARD_LINES);
    if more {
        if let Some(last) = lines.last_mut() {
            *last = fit_text_prefix(font, &format!("{last} …"), room, hover_card_text_size());
        }
    }
    lines
}

/// Starts right of the rail into the conversation (never over the chat list) and is intentionally
/// narrower than a bubble to preview only the opening.
/// Both text wrapping and box width must come from here so they never mismatch.
pub(crate) fn transcript_mark_card_room(sidebar: i32, width: i32) -> (i32, i32) {
    let theme = mutator_theme();
    let left = sidebar
        .saturating_add(TRANSCRIPT_MARK_RAIL_WIDTH)
        .saturating_add(HOVER_CARD_GAP);
    let widest = theme
        .metric(theme.spacing().transcript.mark_card_width)
        .min(width.saturating_sub(left.saturating_add(HOVER_CARD_MARGIN)))
        .max(HOVER_CARD_PADDING * 2 + 2);
    (left, widest)
}

pub(crate) fn transcript_mark_card_heading(
    kind: TranscriptMarkKind,
    message: &ChatMessage,
    today: Option<CivilTime>,
) -> String {
    let heading = kind.card_heading();
    today
        .zip(message.at_unix_ms.and_then(local_civil_time))
        .map_or_else(
            || heading.to_owned(),
            |(today, at)| format!("{heading} at {}", message_time_label(at, today)),
        )
}

/// Draws the mark rail; `reading` must match the exact block range drawn this frame so lit dots and
/// visible messages never disagree.
pub(crate) fn draw_transcript_marks(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    marks: &[TranscriptMark],
    reading: Range<usize>,
    hovered: Option<usize>,
) {
    for mark in marks {
        let lit = hovered == Some(mark.block);
        let area = transcript_mark_area(sidebar, *mark, lit);
        rounded_rect(
            canvas,
            area.x,
            area.y,
            area.width,
            area.height,
            area.height / 2,
            transcript_mark_color(mark.kind, reading.contains(&mark.block), lit),
        );
    }
}

/// Reader marks light in caret purple while on screen; gate marks use their bubble accent faded by
/// [`TRANSCRIPT_GATE_MARK_REST_FADE`] at rest so pass, fail, and reader marks read apart.
/// Hovered marks all share the same bright color.
pub(crate) fn transcript_mark_color(kind: TranscriptMarkKind, reading: bool, lit: bool) -> Color {
    let theme = mutator_theme();
    let palette = &theme.palette().transcript;
    match kind {
        _ if lit => theme.color(palette.mark_hover),
        TranscriptMarkKind::Written if reading => theme.color(palette.mark_reading),
        TranscriptMarkKind::Written => theme.color(palette.mark),
        TranscriptMarkKind::Gate(gate) if reading => gate.palette().1,
        TranscriptMarkKind::Gate(gate) => mix_color(
            gate.palette().1,
            theme.color(theme.palette().window.background),
            TRANSCRIPT_GATE_MARK_REST_FADE,
        ),
    }
}

pub(crate) fn transcript_mark_area(sidebar: i32, mark: TranscriptMark, hovered: bool) -> Area {
    let size = if hovered {
        TRANSCRIPT_MARK_HOVER_SIZE
    } else {
        TRANSCRIPT_MARK_SIZE
    };
    Area {
        x: transcript_mark_column(sidebar) - size / 2,
        y: mark.y - size / 2,
        width: size,
        height: size,
    }
}

/// Picks the nearest mark within reach rather than the first so crowded marks on an overfull rail
/// each own the rows closer to them than to neighbors.
pub(crate) fn transcript_mark_at(
    marks: &[TranscriptMark],
    sidebar: i32,
    x: f64,
    y: f64,
) -> Option<usize> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    if x < f64::from(sidebar) || x >= f64::from(sidebar.saturating_add(TRANSCRIPT_MARK_RAIL_WIDTH))
    {
        return None;
    }
    marks
        .iter()
        .map(|mark| (mark.block, (f64::from(mark.y) - y).abs()))
        .filter(|(_, away)| *away <= f64::from(TRANSCRIPT_MARK_REACH))
        .min_by(|(_, one), (_, other)| one.total_cmp(other))
        .map(|(block, _)| block)
}

/// Hit-test strip (also used by the source inspector) extending up to [`transcript_mark_at`]'s
/// reach, clamped halfway to adjacent marks.
pub(crate) fn transcript_mark_press_area(
    marks: &[TranscriptMark],
    sidebar: i32,
    block: usize,
) -> Option<Area> {
    let mark = marks.iter().find(|mark| mark.block == block)?;
    let halfway = |other: &TranscriptMark| (mark.y + other.y).div_euclid(2);
    let top = marks
        .iter()
        .filter(|other| other.y < mark.y)
        .map(halfway)
        .fold(mark.y - TRANSCRIPT_MARK_REACH, i32::max);
    let bottom = marks
        .iter()
        .filter(|other| other.y > mark.y)
        .map(halfway)
        .fold(mark.y + TRANSCRIPT_MARK_REACH, i32::min)
        + 1;
    Some(Area {
        x: sidebar,
        y: top,
        width: TRANSCRIPT_MARK_RAIL_WIDTH,
        height: bottom - top,
    })
}

/// Fixed-spaced mark run centered in the band, deliberately independent of scrollbar proportions,
/// message heights, or agent output.
/// Only the order and count of reader messages and finished gates affect placement so marks stay
/// stationary while reading.
#[cfg(test)]
pub(crate) fn transcript_marks(layout: &TranscriptLayout) -> Vec<TranscriptMark> {
    place_transcript_marks(
        layout,
        layout
            .blocks
            .iter()
            .enumerate()
            .take(layout.recorded_blocks())
            .filter_map(|(block, message)| {
                Some((
                    layout.base.saturating_add(block),
                    TranscriptMarkKind::of(&message.message)?,
                ))
            }),
    )
}

/// The complete conversation owns the rail; paging and eviction of rendered
/// text must never remove a mark or change the message a press names.
pub(crate) fn transcript_marks_for_chat(
    layout: &TranscriptLayout,
    chat: &Chat,
) -> Vec<TranscriptMark> {
    place_transcript_marks(layout, chat.core.transcript_mark_entries())
}

fn place_transcript_marks(
    layout: &TranscriptLayout,
    entries: impl Iterator<Item = (usize, TranscriptMarkKind)>,
) -> Vec<TranscriptMark> {
    let band = layout.band_bottom.saturating_sub(layout.band_top);
    let (top, bottom) = (
        layout.band_top.saturating_add(TRANSCRIPT_MARK_INSET),
        layout.band_bottom.saturating_sub(TRANSCRIPT_MARK_INSET),
    );
    if band <= 0 || bottom < top {
        return Vec::new();
    }
    let blocks = entries.collect::<Vec<_>>();
    let Some(gaps) = blocks.len().checked_sub(1) else {
        return Vec::new();
    };
    if gaps == 0 {
        let (block, kind) = blocks[0];
        return vec![TranscriptMark {
            block,
            y: top.saturating_add(bottom.saturating_sub(top) / 2),
            kind,
        }];
    }

    let room = bottom.saturating_sub(top);
    let gaps = i64::try_from(gaps).unwrap_or(i64::MAX);
    let preferred_span = gaps.saturating_mul(i64::from(TRANSCRIPT_MARK_SPACING));
    let span = preferred_span.min(i64::from(room));
    let first = i64::from(top) + (i64::from(room) - span) / 2;
    blocks
        .into_iter()
        .enumerate()
        .map(|(index, (block, kind))| TranscriptMark {
            block,
            // Divide full span per index rather than rounding pitch to avoid cumulative drift.
            y: (first + span.saturating_mul(i64::try_from(index).unwrap_or(i64::MAX)) / gaps)
                .clamp(i64::from(top), i64::from(bottom)) as i32,
            kind,
        })
        .collect()
}

/// The column the rail's dots are drawn down, which is the middle of the
/// clear strip an agent's bubble keeps from the sidebar.
const fn transcript_mark_column(sidebar: i32) -> i32 {
    sidebar + TRANSCRIPT_MARK_RAIL_WIDTH / 2
}
