use super::{code::*, layout::build::*, layout::inlays::*, layout::model::*, style::*, support::*};

/// Starting global transcript line index per block, matching LineSelection coordinates.
pub(crate) fn block_line_starts(layout: &TranscriptLayout) -> &[usize] {
    &layout.line_starts
}

pub(crate) struct PlacedLine<'a> {
    pub(crate) index: usize,
    pub(crate) line: &'a markdown::Line,
    /// Message inlays needed so hit-test width measurements match layout placement.
    pub(crate) inlays: &'a [MessageInlay],
    pub(crate) left: i32,
    pub(crate) top: i32,
}

/// Returns the link at (x, y), measured with the renderer's font pass so click bounds match
/// rendered glyphs.
pub(crate) fn placed_link_at<'a>(
    lines: &'a [PlacedLine<'a>],
    x: f32,
    y: i32,
    measure: impl Fn(&[MessageInlay], &str, f32) -> f32,
) -> Option<&'a markdown::Link> {
    if !x.is_finite() {
        return None;
    }
    let line = lines
        .iter()
        .find(|line| y >= line.top && y < line.top.saturating_add(line.line.height))?;
    line.line.runs.iter().find_map(|run| {
        let link = run.link.as_ref()?;
        let left = line.left.saturating_add(run.x) as f32;
        let right = left
            + measure(
                line.inlays,
                &line.line.text[run.range.clone()],
                line.line.size,
            );
        (x >= left && x < right).then_some(link)
    })
}

/// Lay the visible conversation lines out exactly as `render_conversation`
/// draws them, top to bottom, so a click lands on the text the reader sees.
pub(crate) fn placed_transcript_lines<'a>(
    layout: &'a TranscriptLayout,
    sidebar: i32,
    width: i32,
    offset_from_end: i32,
) -> Vec<PlacedLine<'a>> {
    let starts = block_line_starts(layout);
    let mut placed = Vec::new();
    for (index, y) in layout.visible_blocks(offset_from_end) {
        // The thinking indicator takes its place in the flow but holds no
        // text, so nothing of it is selectable.
        let Some(block) = layout.blocks.get(index) else {
            if layout.provider_activity_index() == Some(index) {
                if let Some(activity) = &layout.provider_activity {
                    place_activity_lines(
                        &mut placed,
                        layout,
                        activity,
                        y,
                        layout.trailing_activity_line_start(),
                        sidebar,
                    );
                }
            }
            continue;
        };
        let left = bubble_left(sidebar, width, block) + bubble_text_inset();
        let bubble_y = y + bubble_block_drop();
        for line_index in block.visible_line_range(bubble_y, layout.band_top, layout.band_bottom) {
            let line = &block.lines[line_index];
            placed.push(PlacedLine {
                index: starts[index] + line_index,
                line,
                inlays: &block.inlays,
                left,
                top: block.line_top(bubble_y, line_index),
            });
        }
        if let Some(activity) = &block.activity_after {
            place_activity_lines(
                &mut placed,
                layout,
                activity,
                y.saturating_add(block.block_height),
                starts[index] + block.lines.len(),
                sidebar,
            );
        }
    }
    placed
}

fn place_activity_lines<'a>(
    placed: &mut Vec<PlacedLine<'a>>,
    layout: &TranscriptLayout,
    activity: &'a super::activity::ProviderActivityBlock,
    y: i32,
    start: usize,
    sidebar: i32,
) {
    let visible = super::activity::provider_activity_visible_lines(
        y,
        layout.band_top,
        layout.band_bottom,
        super::activity::provider_activity_block_lines(activity),
    );
    let first = usize::try_from(visible.start.saturating_sub(1).max(0)).unwrap_or(usize::MAX);
    let end = usize::try_from(visible.end.saturating_sub(1).max(0)).unwrap_or(usize::MAX);
    for (index, line) in activity.text_lines.iter().enumerate().take(end).skip(first) {
        placed.push(PlacedLine {
            index: start + index,
            line,
            inlays: &[],
            left: sidebar + bubble_side_margin(),
            top: activity.text_line_top(y, index),
        });
    }
}
#[derive(Clone, Debug, Default)]
pub(crate) struct TranscriptHit {
    pub(crate) link: Option<markdown::Link>,
    pub(crate) code: Option<CodeHit>,
    pub(crate) inlay: Option<TranscriptInlayHit>,
}
/// Lightweight Copy key (block, inlay) into the layout; the expansion text is re-read when drawing
/// the hover card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TranscriptInlayKey {
    pub(crate) block: usize,
    pub(crate) inlay: usize,
}

/// One rich item under the pointer, together with the only distinction a
/// press needs: pictures open, while source-aware widget badges remain text
/// a reader can sweep a selection through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TranscriptInlayHit {
    pub(crate) key: TranscriptInlayKey,
    pub(crate) picture: bool,
}

/// Clipped rect for a message inlay; shared by rendering, hit-testing, and hover card placement.
pub(crate) fn inlay_area(
    block: &MessageBlock,
    inlay: &MessageInlay,
    bubble_y: i32,
    text_left: i32,
) -> Area {
    let line_top = block.line_top(bubble_y, inlay.line);
    // The item rests on the row its line's own words are written along,
    // clear of the bottom of that line, exactly as the message field stands a
    // picture on the row it was written into.
    let bottom = block
        .lines
        .get(inlay.line)
        .map_or(inlay.height + MESSAGE_INLAY_INSET * 2, |line| line.height)
        .saturating_sub(MESSAGE_INLAY_INSET);
    Area {
        x: text_left
            .saturating_add(inlay.x)
            .saturating_add(MESSAGE_INLAY_GAP),
        y: line_top
            .saturating_add(bottom)
            .saturating_sub(inlay.height.max(1)),
        width: inlay.width.max(1),
        height: inlay.height.max(1),
    }
}

pub(crate) fn placed_inlay_at(
    layout: &TranscriptLayout,
    sidebar: i32,
    width: i32,
    offset_from_end: i32,
    x: f64,
    y: f64,
) -> Option<TranscriptInlayHit> {
    if !x.is_finite()
        || !y.is_finite()
        || y < f64::from(layout.band_top)
        || y >= f64::from(layout.band_bottom)
    {
        return None;
    }
    for (index, top) in layout.visible_blocks(offset_from_end) {
        let Some(block) = layout.blocks.get(index) else {
            continue;
        };
        let text_left = bubble_left(sidebar, width, block) + bubble_text_inset();
        let bubble_y = top + bubble_block_drop();
        let visible = block.visible_line_range(bubble_y, layout.band_top, layout.band_bottom);
        let first = block
            .inlays
            .partition_point(|inlay| inlay.line < visible.start);
        let end = block
            .inlays
            .partition_point(|inlay| inlay.line < visible.end);
        if let Some((inlay, item)) = block.inlays[first..end]
            .iter()
            .enumerate()
            .find(|(_, inlay)| inlay_area(block, inlay, bubble_y, text_left).contains(x, y))
        {
            return Some(TranscriptInlayHit {
                key: TranscriptInlayKey {
                    block: index,
                    inlay: first.saturating_add(inlay),
                },
                picture: matches!(&item.kind, MessageInlayKind::Picture(_)),
            });
        }
    }
    None
}

pub(crate) fn placed_inlay_area(
    layout: &TranscriptLayout,
    sidebar: i32,
    width: i32,
    offset_from_end: i32,
    key: TranscriptInlayKey,
) -> Option<Area> {
    let top = layout
        .visible_blocks(offset_from_end)
        .find(|(index, _)| *index == key.block)
        .map(|(_, top)| top)?;
    let block = layout.blocks.get(key.block)?;
    let inlay = block.inlays.get(key.inlay)?;
    let text_left = bubble_left(sidebar, width, block) + bubble_text_inset();
    Some(inlay_area(
        block,
        inlay,
        top + bubble_block_drop(),
        text_left,
    ))
}

/// Builds hover-card lines by truncating rather than reflowing the expansion so indented structure
/// stays intact, reporting omitted lines when clipped.
pub(crate) fn message_inlay_card_lines(
    font: &Font,
    expansion: &str,
    width: i32,
    height: i32,
) -> Vec<String> {
    let content_width = MESSAGE_INLAY_CARD_MAX_WIDTH
        .min(width - HOVER_CARD_MARGIN * 2 - HOVER_CARD_PADDING * 2)
        .max(1);
    let room =
        ((height - HOVER_CARD_MARGIN * 2 - HOVER_CARD_PADDING * 2 - hover_card_heading_height())
            / hover_card_line_height())
        .max(1) as usize;
    let written: Vec<&str> = expansion.split('\n').collect();
    let shown = written.len().min(room);
    let mut lines: Vec<String> = written
        .iter()
        .take(if written.len() > room {
            shown.saturating_sub(1)
        } else {
            shown
        })
        .map(|line| fit_text_prefix(font, line, content_width, hover_card_text_size()))
        .collect();
    if written.len() > room {
        let left = written.len() - lines.len();
        lines.push(fit_text_prefix(
            font,
            &format!("… and {left} more lines"),
            content_width,
            hover_card_text_size(),
        ));
    }
    lines
}

/// Where that card stands: beside the item that raised it, below it when the
/// window has room and above it when it has not, and never off the window.
pub(crate) fn message_inlay_card(
    font: &Font,
    width: i32,
    height: i32,
    area: Area,
    lines: &[String],
) -> Area {
    let content = lines.iter().fold(1, |content: i32, line| {
        content.max(text_width(font, line, hover_card_text_size()).ceil() as i32)
    });
    let card_width = (content + HOVER_CARD_PADDING * 2)
        .min(MESSAGE_INLAY_CARD_MAX_WIDTH)
        .min(width - HOVER_CARD_MARGIN * 2)
        .max(HOVER_CARD_PADDING * 2 + 2);
    let card_height = HOVER_CARD_PADDING * 2
        + hover_card_heading_height()
        + i32::try_from(lines.len()).unwrap_or(1).max(1) * hover_card_line_height();
    let below = area.y + area.height + HOVER_CARD_GAP;
    let above = area.y - HOVER_CARD_GAP - card_height;
    let y = if below + card_height + HOVER_CARD_MARGIN <= height {
        below
    } else {
        above
    };
    Area {
        x: area
            .x
            .min(width - HOVER_CARD_MARGIN - card_width)
            .max(HOVER_CARD_MARGIN),
        y: y.min(height - HOVER_CARD_MARGIN - card_height)
            .max(HOVER_CARD_MARGIN),
        width: card_width,
        height: card_height,
    }
}

pub(crate) fn laid_out_inlay(
    layout: &TranscriptLayout,
    key: TranscriptInlayKey,
) -> Option<&MessageInlay> {
    let block = layout.blocks.get(key.block)?;
    block.inlays.get(key.inlay)
}

pub(crate) fn laid_out_inlay_expansion(
    layout: &TranscriptLayout,
    key: TranscriptInlayKey,
) -> Option<&str> {
    let block = layout.blocks.get(key.block)?;
    let inlay = laid_out_inlay(layout, key)?;
    block.message.text.get(inlay.expansion.clone())
}
/// Maps (x, y) to a transcript position; rows above/below clamp to start/end for drag selection,
/// and inter-line gaps (bubble gaps, speaker labels) map to the line above.
pub(crate) fn transcript_position_at(
    lines: &[PlacedLine],
    x: f32,
    y: i32,
    advance: impl Fn(&[MessageInlay], char, f32) -> f32,
) -> Option<TextPosition> {
    let first = lines.first()?;
    let last = lines.last().unwrap_or(first);
    if y < first.top {
        return Some(TextPosition {
            line: first.index,
            byte: 0,
        });
    }
    if y >= last.top + last.line.height {
        return Some(TextPosition {
            line: last.index,
            byte: last.line.text.len(),
        });
    }
    let placed = lines
        .iter()
        .rev()
        .find(|line| line.top <= y)
        .unwrap_or(first);
    Some(TextPosition {
        line: placed.index,
        byte: placed
            .line
            .byte_at_column(x - placed.left as f32, |character| {
                advance(placed.inlays, character, placed.line.size)
            }),
    })
}
