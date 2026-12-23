use super::super::{cache::pictures::*, style::*, support::*};

/// Read-back representation of a rich draft item reconstructed solely for drawing; the conversation
/// retains and copies only the original expansion bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MessageInlay {
    /// Control character (impossible in written messages) substituted into laid-out lines with the
    /// item's width and drawn as the item instead of a glyph.
    pub(crate) mark: char,
    /// The laid-out line it was placed on, and the column its mark stands at
    /// in that line. Both are measured once, where the line is laid out, so
    /// drawing and hit-testing never measure it again.
    pub(crate) line: usize,
    pub(crate) x: i32,
    /// The bytes of the message it was sent as. The card shows them and a
    /// copy hands them over; nothing keeps a second copy of them.
    pub(crate) expansion: Range<usize>,
    pub(crate) kind: MessageInlayKind,
    /// The box it is drawn in, in logical pixels.
    pub(crate) width: i32,
    pub(crate) height: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MessageInlayKind {
    /// Shared with the conversation's picture cache, so laying a message out
    /// again never copies a thumbnail.
    Picture(Arc<DrawnPicture>),
    /// A still decoded from the original video attachment. Unlike a picture
    /// miniature it is not a complete-image button; the message continues to
    /// carry and select the video's path.
    Video(Arc<DrawnPicture>),
    Widget {
        label: String,
    },
}

/// Viewport projection mode: Rich Markdown (default), Literal plain text for an oversized visible
/// message, or Deferred offscreen placeholder replaced once scrolled into view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum MessageLayoutAdmission {
    Rich,
    Literal,
    #[default]
    Deferred,
}

impl From<bool> for MessageLayoutAdmission {
    fn from(admitted: bool) -> Self {
        if admitted {
            Self::Rich
        } else {
            Self::Deferred
        }
    }
}

impl MessageInlay {
    fn advance(&self) -> f32 {
        (self.width + MESSAGE_INLAY_GAP * 2) as f32
    }

    pub(in crate::ui::transcript) fn retained_bytes(&self) -> usize {
        mem::size_of::<Self>().saturating_add(match &self.kind {
            // The thumbnail itself belongs to the picture cache, which
            // charges for it once however many messages draw it.
            MessageInlayKind::Picture(_) | MessageInlayKind::Video(_) => 0,
            MessageInlayKind::Widget { label } => label.capacity(),
        })
    }
}

/// Lays out one message. When `outside` is set (e.g. Quarantine chats), forces plain
/// `markdown::outside_text` with no picture, video, or widget inlays so referenced paths are never
/// read or decoded.
pub(crate) fn lay_out_message(
    source: &str,
    room: markdown::Room,
    size: f32,
    font: &Font,
    admission: impl Into<MessageLayoutAdmission>,
    outside: bool,
    pictures: &mut TranscriptPictureCache,
) -> (Vec<markdown::Line>, Vec<MessageInlay>, bool) {
    let admission = admission.into();
    // Parsing and its preliminary wraps can ask for the same character many
    // times. Outline bounds are immutable for this font and exact size; keep
    // one measurement per distinct pair during this projection only.
    let advances = std::cell::RefCell::new(HashMap::new());
    let glyph = |character, size: f32| {
        *advances
            .borrow_mut()
            .entry((character, size.to_bits()))
            .or_insert_with(|| font.metrics(character, size).advance_width)
    };
    let code_advances = std::cell::RefCell::new(HashMap::new());
    let code_glyph = |character, size: f32| {
        *code_advances
            .borrow_mut()
            .entry((character, size.to_bits()))
            .or_insert_with(|| font.code().metrics(character, size).advance_width)
    };
    let plain = || {
        let metrics = markdown::Metrics {
            size,
            advance: &glyph,
            code_advance: &code_glyph,
            line_box: &message_line_box,
            fences: code_bar_style(font),
            captions: markdown_captions(),
        };
        let lay_out = || match admission {
            MessageLayoutAdmission::Rich => markdown::layout(source, room, &metrics),
            MessageLayoutAdmission::Literal => markdown::layout_literal(source, room, &metrics),
            MessageLayoutAdmission::Deferred => {
                markdown::layout_admitted(source, room, &metrics, false)
            }
        };
        (
            shape_message_lines(
                font,
                if outside {
                    markdown::outside_text(lay_out)
                } else {
                    lay_out()
                },
                &[],
                room.text,
                admission != MessageLayoutAdmission::Deferred,
            ),
            Vec::new(),
            admission == MessageLayoutAdmission::Deferred,
        )
    };
    if admission != MessageLayoutAdmission::Rich || outside {
        return plain();
    }
    let found = message_inlay_sources(source);
    if found.is_empty() {
        return plain();
    }
    // A mark this message already carries is one this window did not put
    // there, so it is left to the marks it can give out alone.
    let mut marks = (PICTURE_MARK_FIRST..=PICTURE_MARK_LAST)
        .filter_map(char::from_u32)
        .filter(|mark| !source.contains(*mark));
    let mut inlays: Vec<MessageInlay> = Vec::new();
    let mut drawn = String::new();
    let mut shifts: Vec<MessageInlayShift> = Vec::new();
    let mut at = 0;
    for (span, item) in found {
        // Unrenderable attachments or items exceeding the mark budget stay as literal source text,
        // matching the draft message field's fallback.
        let Some((kind, width, height)) = (match item {
            MessageInlaySource::Picture(path) => pictures.drawn(path).map(|picture| {
                let (width, height) = (picture.width, picture.height);
                (MessageInlayKind::Picture(picture), width, height)
            }),
            MessageInlaySource::Video(path) => pictures.drawn(path).map(|picture| {
                let (width, height) = (picture.width, picture.height);
                (MessageInlayKind::Video(picture), width, height)
            }),
            MessageInlaySource::Widget { label } => {
                let (width, height) = widget_badge_box(font, &label);
                Some((MessageInlayKind::Widget { label }, width, height))
            }
        }) else {
            continue;
        };
        let Some(mark) = marks.next() else {
            break;
        };
        drawn.push_str(source.get(at..span.start).unwrap_or_default());
        let mark_at = drawn.len();
        drawn.push(mark);
        shifts.push(MessageInlayShift {
            drawn: mark_at..drawn.len(),
            source: span.clone(),
        });
        at = span.end;
        inlays.push(MessageInlay {
            mark,
            // Where it lands is decided by the layout below, and an item the
            // layout never places is not drawn at all.
            line: usize::MAX,
            x: 0,
            expansion: span,
            kind,
            width,
            height,
        });
    }
    if inlays.is_empty() {
        return plain();
    }
    drawn.push_str(source.get(at..).unwrap_or_default());
    let widths: Vec<(char, f32)> = inlays
        .iter()
        .map(|inlay| (inlay.mark, inlay.advance()))
        .collect();
    let advance = |character: char, size: f32| {
        widths
            .iter()
            .find(|(mark, _)| *mark == character)
            .map_or_else(|| glyph(character, size), |(_, width)| *width)
    };
    let code_advance = |character: char, size: f32| {
        widths
            .iter()
            .find(|(mark, _)| *mark == character)
            .map_or_else(|| code_glyph(character, size), |(_, width)| *width)
    };
    let mut lines = {
        let metrics = markdown::Metrics {
            size,
            advance: &advance,
            code_advance: &code_advance,
            line_box: &message_line_box,
            fences: code_bar_style(font),
            captions: markdown_captions(),
        };
        markdown::layout(&drawn, room, &metrics)
    };
    lines = shape_message_lines(font, lines, &inlays, room.text, true);
    for (index, line) in lines.iter_mut().enumerate() {
        // A fenced block hands over the bytes it was written as, and those are
        // the message's own rather than this copy's.
        line.code = line.code.clone().map(|code| {
            source_offset(&shifts, code.start, false)..source_offset(&shifts, code.end, true)
        });
        let mut tallest = 0;
        let measured: &dyn Fn(char, f32) -> f32 = if line.is_code_block() {
            &code_advance
        } else {
            &advance
        };
        for (byte, character) in line.text.char_indices() {
            let Some(inlay) = inlays.iter_mut().find(|inlay| inlay.mark == character) else {
                continue;
            };
            inlay.line = index;
            inlay.x = line
                .column_at(byte, |text| {
                    text.chars()
                        .map(|character| measured(character, line.size))
                        .sum()
                })
                .round() as i32;
            tallest = tallest.max(inlay.height);
        }
        // A line carrying an item is as tall as the tallest of them, with the
        // clear rows every drawn item keeps, and its own words are written
        // along its last row exactly as the message field writes them.
        let wanted = tallest
            .saturating_add(MESSAGE_INLAY_INSET * 2)
            .saturating_add(line.head());
        if tallest > 0 && wanted > line.height {
            line.baseline = line.baseline.saturating_add(wanted - line.height);
            line.height = wanted;
        }
    }
    inlays.retain(|inlay| inlay.line != usize::MAX);
    // Visible-range lookup binary-searches by line; sort explicitly so reordered spans cannot break
    // it.
    inlays.sort_by_key(|inlay| inlay.line);
    (lines, inlays, false)
}

/// Maps a mark's byte span in the laid-out text to its original span in `source`; only fenced code
/// blocks read this to recover their original source bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MessageInlayShift {
    drawn: Range<usize>,
    source: Range<usize>,
}

/// Maps a byte offset in laid-out text back to `source`; boundaries inside a mark snap to
/// `source.start` (opening) or `source.end` (closing) so the whole expansion stays intact.
pub(crate) fn source_offset(shifts: &[MessageInlayShift], drawn: usize, closing: bool) -> usize {
    let mut source = drawn as i64;
    for shift in shifts {
        if drawn < shift.drawn.end {
            if drawn > shift.drawn.start {
                return if closing {
                    shift.source.end
                } else {
                    shift.source.start
                };
            }
            break;
        }
        source += shift.source.len() as i64 - shift.drawn.len() as i64;
    }
    usize::try_from(source).unwrap_or(0)
}

pub(crate) fn message_inlay_at_mark(
    inlays: &[MessageInlay],
    character: char,
) -> Option<&MessageInlay> {
    if !is_picture_mark(character) {
        return None;
    }
    inlays.iter().find(|inlay| inlay.mark == character)
}

pub(crate) fn message_advance(
    font: &Font,
    inlays: &[MessageInlay],
    character: char,
    size: f32,
) -> f32 {
    match message_inlay_at_mark(inlays, character) {
        Some(inlay) => inlay.advance(),
        None => font.metrics(character, size).advance_width,
    }
}

pub(crate) fn message_text_width(
    font: &Font,
    inlays: &[MessageInlay],
    text: &str,
    size: f32,
) -> f32 {
    if inlays.is_empty() {
        return text_width(font, text, size);
    }
    text.chars()
        .map(|character| message_advance(font, inlays, character, size))
        .sum()
}

/// Iterates glyph-drawing pieces of a run with their starting x; skips mark characters while
/// advancing the pen by the inlay's width so trailing text matches layout.
pub(crate) fn for_each_run_piece(
    font: &Font,
    line: &markdown::Line,
    run: &markdown::Run,
    inlays: &[MessageInlay],
    mut draw: impl FnMut(i32, Range<usize>),
) {
    // Shaped lines already position inline objects and omit their glyphs (including RTL).
    if line.shaped.is_some() {
        draw(run.x, run.range.clone());
        return;
    }
    let Some(text) = line.text.get(run.range.clone()) else {
        return;
    };
    if inlays.is_empty()
        || !text
            .chars()
            .any(|character| message_inlay_at_mark(inlays, character).is_some())
    {
        draw(run.x, run.range.clone());
        return;
    }
    let mut pen = run.x as f32;
    let mut piece: Option<(f32, usize)> = None;
    let mut at = run.range.start;
    for character in text.chars() {
        if message_inlay_at_mark(inlays, character).is_some() {
            if let Some((x, start)) = piece.take() {
                draw(x.round() as i32, start..at);
            }
        } else if piece.is_none() {
            piece = Some((pen, at));
        }
        pen += message_advance(font, inlays, character, line.size);
        at = at.saturating_add(character.len_utf8());
    }
    if let Some((x, start)) = piece {
        draw(x.round() as i32, start..at);
    }
}

/// Measures a pointed-widget badge box (one row tall, clamped to [`PICTURE_MAX_WIDTH`]); names
/// exceeding the cap are ellipsized at draw time.
pub(crate) fn widget_badge_size(font: &Font, selection: &WidgetSelection) -> (i32, i32) {
    widget_badge_box(
        font,
        &crate::widget_pointer_label(&selection.inspection.nodes[selection.selected].label),
    )
}

/// The same box, measured from the name alone. A message that has been sent
/// carries the name rather than the hierarchy, and its bubble draws exactly
/// the badge the field drew.
pub(crate) fn widget_badge_box(font: &Font, label: &str) -> (i32, i32) {
    let label_width = text_width(font, label, widget_badge_text_size()).ceil() as i32;
    let width = WIDGET_BADGE_LABEL_LEFT
        .saturating_add(label_width)
        .saturating_add(WIDGET_BADGE_PADDING)
        .min(PICTURE_MAX_WIDTH);
    (width, widget_badge_height())
}

/// The box a dropped-chat mark takes in the draft. The title is captured when
/// the link is authored, so later renames cannot resize or silently rewrite an
/// unsent message.
pub(crate) fn chat_badge_size(font: &Font, chat: &DraftChatLink) -> (i32, i32) {
    chat_badge_box(font, &chat.title)
}

/// The box a pasted wishlist reference takes in the draft. Its title is
/// captured with the reference, like a chat link's, so the badge says the
/// same thing after the entry itself has been deleted.
pub(crate) fn wishlist_badge_size(font: &Font, entry: &DraftWishlistReference) -> (i32, i32) {
    chat_badge_box(font, &entry.title)
}

/// Measure a chat badge from the title alone, for the copy that follows the
/// pointer before it has entered the draft.
pub(crate) fn chat_badge_box(font: &Font, title: &str) -> (i32, i32) {
    let label_width = text_width(font, title, widget_badge_text_size()).ceil() as i32;
    let width = CHAT_BADGE_LABEL_LEFT
        .saturating_add(label_width)
        .saturating_add(WIDGET_BADGE_PADDING)
        .min(PICTURE_MAX_WIDTH);
    (width, widget_badge_height())
}

/// Bind immutable geometry once to admitted lines. Decoration/table placement
/// stays explicit; ordinary prose is shaped across style runs so joining and
/// ligatures are not broken by colour or emphasis.
pub(in crate::ui::transcript) fn shape_message_lines(
    font: &Font,
    mut lines: Vec<markdown::Line>,
    inlays: &[MessageInlay],
    room: i32,
    admitted: bool,
) -> Vec<markdown::Line> {
    if !admitted {
        return lines;
    }
    let objects: Vec<_> = inlays.iter().map(|i| (i.mark, i.advance())).collect();
    lines = reflow_shaped_prose(font, lines, &objects, room);
    for line in &mut lines {
        if line.diagram.is_some() || line.shaped.is_some() {
            continue;
        }
        let explicit = line.table
            || line
                .runs
                .windows(2)
                .any(|runs| runs[0].range.end != runs[1].range.start);
        let layout = if explicit {
            let mut layout = seeddesk_ui::text_layout::LineLayout {
                source_len: line.text.len(),
                ..Default::default()
            };
            let mut groups: Vec<(i32, Range<usize>)> = Vec::new();
            for run in &line.runs {
                if let Some((_, range)) =
                    groups.last_mut().filter(|(_, r)| r.end == run.range.start)
                {
                    range.end = run.range.end;
                } else {
                    groups.push((run.x, run.range.clone()));
                }
            }
            for (x, range) in groups {
                let shaped = font.for_line(line).layout_objects(
                    &line.text[range.clone()],
                    line.size,
                    &objects,
                );
                layout.ascent = layout.ascent.max(shaped.ascent);
                layout.descent = layout.descent.max(shaped.descent);
                for mut glyph in shaped.glyphs.clone() {
                    glyph.x += x as f32;
                    glyph.source.start += range.start;
                    glyph.source.end += range.start;
                    layout.glyphs.push(glyph);
                }
                for mut cluster in shaped.clusters.clone() {
                    cluster.x += x as f32;
                    cluster.source.start += range.start;
                    cluster.source.end += range.start;
                    layout.clusters.push(cluster);
                }
                layout.width = layout.width.max(x as f32 + shaped.width);
            }
            layout.rebuild_carets();
            layout
        } else {
            let offset = line.runs.first().map_or(0, |r| r.x);
            let mut layout = (*font
                .for_line(line)
                .layout_objects(&line.text, line.size, &objects))
            .clone();
            for glyph in &mut layout.glyphs {
                glyph.x += offset as f32;
            }
            for cluster in &mut layout.clusters {
                cluster.x += offset as f32;
            }
            for caret in &mut layout.carets {
                caret.x += offset as f32;
            }
            layout.width += offset as f32;
            for run in &mut line.runs {
                run.x = layout
                    .caret_x(seeddesk_ui::text_layout::Caret {
                        byte: run.range.start,
                        ..Default::default()
                    })
                    .unwrap_or(0.0)
                    .round() as i32;
            }
            layout
        };
        line.width = line.width.max(layout.width.ceil() as i32);
        line.shaped = Some(Arc::new(layout));
    }
    lines
}

/// Markdown owns styles and explicit cells. The shared paragraph owns the
/// wrapping and visual order of each admitted ordinary source row.
fn reflow_shaped_prose(
    font: &Font,
    lines: Vec<markdown::Line>,
    objects: &[(char, f32)],
    room: i32,
) -> Vec<markdown::Line> {
    use seeddesk_ui::text_layout::{Direction, Paragraph};
    let explicit = |line: &markdown::Line| {
        line.table
            || line.code.is_some()
            || line.diagram.is_some()
            || line
                .runs
                .windows(2)
                .any(|runs| runs[0].range.end != runs[1].range.start)
    };
    let mut input = lines.into_iter().peekable();
    let mut output = Vec::new();
    while let Some(first) = input.next() {
        if explicit(&first) || first.text.is_empty() {
            output.push(first);
            continue;
        }
        let mut group = vec![first];
        while input.peek().is_some_and(|line| {
            line.continuation
                && !explicit(line)
                && line.size == group[0].size
                && line.decoration == group[0].decoration
        }) {
            group.push(input.next().unwrap());
        }
        let template = &group[0];
        let indent = group
            .iter()
            .filter_map(|line| line.runs.first().map(|run| run.x))
            .max()
            .unwrap_or(0);
        let mut text = String::new();
        let mut spans: Vec<markdown::Run> = Vec::new();
        for line in &group {
            let start = text.len();
            text.push_str(&line.text);
            for mut run in line.runs.iter().cloned() {
                run.range.start += start;
                run.range.end += start;
                if let Some(previous) = spans.last_mut().filter(|previous| {
                    previous.range.end == run.range.start
                        && previous.emphasis == run.emphasis
                        && previous.link == run.link
                }) {
                    previous.range.end = run.range.end;
                } else {
                    spans.push(run);
                }
            }
        }
        let paragraph = Paragraph::new(Arc::from(text), Direction::Auto);
        let face =
            seeddesk_ui::appearance::face(seeddesk_ui::appearance::theme::FaceRole::Interface);
        let mut probe = None;
        #[cfg(test)]
        let (mut probes, mut probe_bytes) = (0_usize, 0_usize);
        let ranges = paragraph.wrap_ranges((room - indent).max(1) as f32, |range| {
            #[cfg(test)]
            {
                probes += 1;
                probe_bytes += range.len();
            }

            let layout = font
                .paragraph_line(&paragraph, range.clone(), template.size, face, objects)
                .unwrap();
            let width = layout.width;
            probe = Some((range, layout));
            width
        });
        #[cfg(test)]
        if paragraph.text().len() > 4096 {
            println!(
                "active paragraph bytes={} probes={probes} probe_bytes={probe_bytes}",
                paragraph.text().len()
            );
        }
        let mut span_at = 0;
        for (row, range) in ranges.into_iter().enumerate() {
            let mut layout = if probe.as_ref().is_some_and(|(r, _)| *r == range) {
                probe.take().unwrap().1
            } else {
                font.paragraph_line(&paragraph, range.clone(), template.size, face, objects)
                    .unwrap()
            };
            let left = if row == 0 {
                template.runs.first().map_or(indent, |r| r.x)
            } else {
                indent
            };
            for glyph in &mut layout.glyphs {
                glyph.x += left as f32;
            }
            for cluster in &mut layout.clusters {
                cluster.x += left as f32;
            }
            for caret in &mut layout.carets {
                caret.x += left as f32;
            }
            layout.width += left as f32;
            let mut line = template.clone();
            line.text = paragraph.text()[range.clone()].to_owned();
            line.runs.clear();
            line.continuation = row != 0 || template.continuation;
            while span_at < spans.len() && spans[span_at].range.end <= range.start {
                span_at += 1;
            }
            for span in spans[span_at..]
                .iter()
                .take_while(|span| span.range.start < range.end)
            {
                let mut run = span.clone();
                run.range = span.range.start.max(range.start) - range.start
                    ..span.range.end.min(range.end) - range.start;
                run.x = layout
                    .caret_x(seeddesk_ui::text_layout::Caret {
                        byte: run.range.start,
                        ..Default::default()
                    })
                    .unwrap_or(left as f32)
                    .round() as i32;
                line.runs.push(run);
            }
            line.width = layout.width.ceil() as i32;
            line.shaped = Some(Arc::new(layout));
            output.push(line);
        }
    }
    output
}
