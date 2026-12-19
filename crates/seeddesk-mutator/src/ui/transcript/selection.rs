use super::{layout::inlays::*, layout::model::*, support::*};

/// Expands rich items to sent bytes and joins soft-wrapped lines without newlines.
pub(crate) fn try_selected_transcript_text(
    selection: LineSelection,
    layout: &TranscriptLayout,
    limit: usize,
) -> Result<String> {
    let mut selected = String::new();
    let mut appended = false;
    let message_lines = layout.blocks.iter().flat_map(|block| {
        block
            .lines
            .iter()
            .map(move |line| (Some(block), line))
            .chain(
                block
                    .activity_after
                    .iter()
                    .flat_map(|activity| activity.text_lines.iter().map(|line| (None, line))),
            )
    });
    let trailing = layout
        .provider_activity
        .iter()
        .flat_map(|activity| activity.text_lines.iter().map(|line| (None, line)));
    for (index, (block, line)) in message_lines.chain(trailing).enumerate() {
        let Some(range) = selection.line_range(index, &line.text) else {
            continue;
        };
        if appended && !line.continuation {
            try_push_bounded_text(&mut selected, "\n", limit)?;
        }
        appended = true;
        for character in line.text.get(range).unwrap_or_default().chars() {
            match block.and_then(|block| {
                message_inlay_at_mark(&block.inlays, character).map(|inlay| (block, inlay))
            }) {
                Some((block, inlay)) => try_push_bounded_text(
                    &mut selected,
                    block
                        .message
                        .text
                        .get(inlay.expansion.clone())
                        .unwrap_or_default(),
                    limit,
                )?,
                None => {
                    let mut encoded = [0; 4];
                    try_push_bounded_text(
                        &mut selected,
                        character.encode_utf8(&mut encoded),
                        limit,
                    )?;
                }
            }
        }
    }
    Ok(selected)
}

/// Returns the selected text from `lines` in one bounded allocation capped at `limit`. All
/// read-only text sweeps (transcript and settings mount paths) route through here to bound
/// clipboard payloads.
pub(crate) fn try_selected_lines_text<'a, I>(
    selection: LineSelection,
    lines: I,
    limit: usize,
) -> Result<String>
where
    I: Iterator<Item = &'a str> + Clone,
{
    try_selected_indexed_lines_text(selection, lines.enumerate(), limit)
}

/// Like `try_selected_lines_text`, but matches lines by their original selection index rather than
/// iterator position. Needed for side-by-side diffs where one file's selectable lines are
/// interleaved with the other file's rows.
pub(crate) fn try_selected_indexed_lines_text<'a, I>(
    selection: LineSelection,
    lines: I,
    limit: usize,
) -> Result<String>
where
    I: Iterator<Item = (usize, &'a str)> + Clone,
{
    let mut bytes = 0usize;
    let mut parts = 0usize;
    for (index, line) in lines.clone() {
        if let Some(range) = selection.line_range(index, line) {
            bytes = bytes
                .checked_add(range.len())
                .and_then(|bytes| bytes.checked_add(usize::from(parts > 0)))
                .filter(|bytes| *bytes <= limit)
                .context("selection exceeds its clipboard byte limit")?;
            parts += 1;
        }
    }
    let mut selected = String::new();
    selected
        .try_reserve_exact(bytes)
        .context("reserve bounded selection")?;
    let mut appended = false;
    for (index, line) in lines {
        if let Some(range) = selection.line_range(index, line) {
            if appended {
                selected.push('\n');
            }
            selected.push_str(&line[range]);
            appended = true;
        }
    }
    Ok(selected)
}
