//! Shared wrapped multiline field used by New App description, template chooser message, and Keep
//! Going goal for caret row placement/movement (and rendering for the latter two) so they cannot
//! diverge.
use super::*;
use seeddesk_ui::text_layout::{Affinity, Caret};

/// Soft-wrap boundary bytes belong to two rows: explicit `line_start` wins, else Trailing stays on
/// the closing row and Leading on the next; hard breaks stay on the closing row.
pub(crate) fn wrapped_caret_line(
    lines: &[Range<usize>],
    caret: Caret,
    line_start: Option<usize>,
) -> usize {
    line_start
        .and_then(|start| lines.binary_search_by_key(&start, |line| line.start).ok())
        .filter(|index| (lines[*index].start..=lines[*index].end).contains(&caret.byte))
        .unwrap_or_else(|| {
            let row = lines
                .partition_point(|line| line.end < caret.byte)
                .min(lines.len().saturating_sub(1));
            let continues = caret.affinity == Affinity::Leading
                && lines.get(row).is_some_and(|line| line.end == caret.byte)
                && lines
                    .get(row + 1)
                    .is_some_and(|next| next.start == caret.byte);
            row + usize::from(continues)
        })
}

/// Returns (target_row, byte_offset) after moving steps rows from line at column pixels. Moving
/// past the first or last row jumps to the start or end of the text.
pub(crate) fn wrapped_vertical_caret(
    text: &str,
    lines: &[Range<usize>],
    line: usize,
    column: f32,
    steps: usize,
    up: bool,
    position: impl Fn(&std::ops::Range<usize>, f32) -> usize,
) -> (usize, usize) {
    let last = lines.len().saturating_sub(1);
    let line = line.min(last);
    let target = if up {
        line.saturating_sub(steps)
    } else {
        line.saturating_add(steps).min(last)
    };
    if target == line {
        return (target, if up { 0 } else { text.len() });
    }
    (target, position(&lines[target], column))
}

/// The first row a field showing `rows` rows starts at while it is held
/// `scrolled` rows down. Text that now fits always starts at its first row,
/// so shortening it cannot leave a blank field behind.
pub(crate) fn wrapped_field_first_line(scrolled: usize, lines: usize, rows: usize) -> usize {
    scrolled.min(lines.saturating_sub(rows.max(1)))
}

/// Where the field must be scrolled to keep `caret_line` among the rows it
/// shows, staying where the wheel left it whenever that caret is already
/// visible.
pub(crate) fn wrapped_field_revealing_line(
    scrolled: usize,
    lines: usize,
    rows: usize,
    caret_line: usize,
) -> usize {
    let rows = rows.max(1);
    let caret_line = caret_line.min(lines.saturating_sub(1));
    let first = wrapped_field_first_line(scrolled, lines, rows);
    if caret_line < first {
        caret_line
    } else if caret_line >= first.saturating_add(rows) {
        wrapped_field_first_line(
            caret_line.saturating_add(1).saturating_sub(rows),
            lines,
            rows,
        )
    } else {
        first
    }
}

#[derive(Clone, Copy)]
pub(crate) struct WrappedFieldWords<'a> {
    pub(crate) heading: &'a str,
    pub(crate) placeholder: &'a str,
    pub(crate) failed: &'a str,
    pub(crate) loading: &'a str,
}

#[derive(Clone, Copy)]
pub(crate) struct WrappedFieldView<'a> {
    pub(crate) layout: TemplateMessageLayout,
    pub(crate) cache: &'a crate::CachedTextLayout,
    pub(crate) editor: &'a Editor,
    pub(crate) scroll: usize,
    pub(crate) line_start: Option<usize>,
    pub(crate) focused: bool,
}

fn wrapped_field_text(theme: &crate::MutatorTheme) -> crate::CachedFieldText {
    let spacing = &theme.spacing().menu;
    crate::CachedFieldText {
        editor_id: 0,
        size: theme.text(theme.typography().menu.hover_card),
        line_height: theme.metric(spacing.hover_card_line_height),
        baseline: theme.metric(spacing.hover_card_text_baseline),
        color: theme.color(theme.palette().menu.hover_card_text),
    }
}

pub(crate) fn render_wrapped_field(
    canvas: &mut Canvas<'_>,
    font: &Font,
    field: WrappedFieldView<'_>,
    caret_visible: bool,
    words: WrappedFieldWords<'_>,
) {
    let theme = mutator_theme();
    let style = wrapped_field_text(&theme);
    let layout = field.layout;
    let pane = layout.pane;
    skins::on(canvas).field(
        pane,
        &looks::dialogs::template_message(field.focused),
        State::REST.focused(field.focused),
    );
    draw_text(
        canvas,
        font,
        layout.left,
        pane.y
            + HOVER_CARD_PADDING
            + theme.metric(theme.spacing().menu.hover_card_heading_baseline),
        words.heading,
        style.size,
        theme.color(theme.palette().menu.hover_card_heading),
    );
    if field.editor.text().is_empty() {
        draw_fitted_text(
            canvas,
            font,
            layout.left,
            layout.top + style.baseline,
            words.placeholder,
            layout.width,
            style.size,
            theme.color(theme.palette().field.placeholder),
        );
    }
    let cache = field.cache;
    cache.scale.set(canvas.scale);
    let geometry = cache.layout(font, field.editor.text(), layout.width, style.size);
    let lines = &geometry.lines;
    let first = layout.first_line(field.scroll, lines.len());
    let marks = looks::dialogs::field_marks();
    for (index, line) in lines.iter().enumerate().skip(first).take(layout.rows) {
        let y = layout.top + (index - first) as i32 * style.line_height;
        if let Some(selected) = field.editor.selection() {
            if let Some(x) = geometry.selected_line_break(index, &selected) {
                skins::on(canvas).field_selection(
                    Area {
                        x: layout.left + x.min(layout.width as f32).round() as i32,
                        y,
                        width: crate::line_break_mark_width(style.size),
                        height: style.line_height,
                    },
                    &marks,
                );
            }
            let selected = selected.start.max(line.start)..selected.end.min(line.end);
            if selected.start < selected.end {
                let x = geometry
                    .width(line, selected.start)
                    .min(layout.width as f32);
                let end = geometry.width(line, selected.end).min(layout.width as f32);
                skins::on(canvas).field_selection(
                    Area {
                        x: layout.left + x.round() as i32,
                        y,
                        width: (end - x).round() as i32,
                        height: style.line_height,
                    },
                    &marks,
                );
            }
        }
        crate::draw_cached_draft_line(
            canvas,
            font,
            layout.left,
            layout.left,
            layout.left + layout.width,
            y,
            1,
            &geometry,
            field.editor.text(),
            line,
            &[],
            &cache.pending,
            &cache.failed,
            crate::CachedFieldText {
                editor_id: std::ptr::from_ref(field.editor) as usize,
                size: style.size,
                line_height: style.line_height,
                baseline: style.baseline,
                color: style.color,
            },
        );
    }
    if field.focused && caret_visible && !lines.is_empty() {
        let line = wrapped_caret_line(lines, field.editor.caret_position(), field.line_start);
        if first <= line && line < first + layout.rows {
            let x = geometry
                .width(&lines[line], field.editor.caret())
                .min(layout.width as f32);
            skins::on(canvas).field_caret(
                Area {
                    x: layout.left + x.round() as i32,
                    y: layout.top + (line - first) as i32 * style.line_height,
                    width: 2,
                    height: style.line_height,
                },
                &marks,
            );
        }
    }
    if geometry.loading || geometry.failed || cache.failed.get() {
        draw_text(
            canvas,
            font,
            layout.left,
            pane.y + pane.height - 3,
            if geometry.failed || cache.failed.get() {
                words.failed
            } else {
                words.loading
            },
            style.size,
            style.color,
        );
    }
    draw_scrollbar(canvas, layout.scrollbar(lines.len(), field.scroll));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_caret_at_a_soft_wrap_stays_on_the_row_it_was_placed_on() {
        // "alpha beta" wrapped after "alpha ": byte 6 ends the first row and
        // starts the second.
        let lines = [0..6, 6..10];
        let at = |byte, affinity| Caret { byte, affinity };
        assert_eq!(
            wrapped_caret_line(&lines, at(6, Affinity::Trailing), None),
            0,
            "the end of the row the wrap closes"
        );
        assert_eq!(
            wrapped_caret_line(&lines, at(6, Affinity::Leading), None),
            1,
            "the start of the row the wrap opens"
        );
        assert_eq!(
            wrapped_caret_line(&lines, at(6, Affinity::Trailing), Some(6)),
            1
        );
        assert_eq!(
            wrapped_caret_line(&lines, at(6, Affinity::Leading), Some(0)),
            0
        );
        assert_eq!(
            wrapped_caret_line(&lines, at(2, Affinity::Leading), Some(6)),
            0,
            "a row the caret has left no longer holds it"
        );
        // A hard break leaves no byte to two rows: before it the caret stays
        // on the row it closes, whichever side it is on.
        let hard = [0..2, 3..5];
        assert_eq!(wrapped_caret_line(&hard, at(2, Affinity::Leading), None), 0);
        assert_eq!(wrapped_caret_line(&hard, at(3, Affinity::Leading), None), 1);
        assert_eq!(
            wrapped_caret_line(&lines, at(10, Affinity::Leading), None),
            1,
            "the end of the text has no row after it"
        );
    }

    #[test]
    fn vertical_moves_keep_their_column_and_stop_at_the_texts_ends() {
        let text = "abcd\nef\nghij";
        let lines = [0..4, 5..7, 8..12];
        let position = |range: &std::ops::Range<usize>, column| {
            range.start + byte_offset_at_x(&text[range.clone()], column, |_| 10.0)
        };
        assert_eq!(
            wrapped_vertical_caret(text, &lines, 0, 30.0, 1, false, position),
            (1, 7),
            "a short row takes the caret to its end"
        );
        assert_eq!(
            wrapped_vertical_caret(text, &lines, 0, 30.0, 2, false, position),
            (2, 11)
        );
        assert_eq!(
            wrapped_vertical_caret(text, &lines, 2, 30.0, 8, true, position),
            (0, 3),
            "a page longer than the text stops at its first row"
        );
        assert_eq!(
            wrapped_vertical_caret(text, &lines, 0, 30.0, 1, true, position),
            (0, 0)
        );
        assert_eq!(
            wrapped_vertical_caret(text, &lines, 2, 10.0, 1, false, position),
            (2, text.len())
        );
    }

    #[test]
    fn a_long_description_holds_the_wheels_place_and_reveals_its_caret() {
        assert_eq!(wrapped_field_first_line(0, 10, 3), 0);
        assert_eq!(
            wrapped_field_first_line(5, 10, 3),
            5,
            "the wheel may hold the field away from its caret"
        );
        assert_eq!(
            wrapped_field_first_line(99, 10, 3),
            7,
            "the end of the description fills the field rather than hanging past it"
        );
        assert_eq!(
            wrapped_field_first_line(7, 2, 3),
            0,
            "a description that shrank to fit always starts at its first line"
        );
        assert_eq!(wrapped_field_revealing_line(3, 10, 3, 3), 3);
        assert_eq!(
            wrapped_field_revealing_line(3, 10, 3, 5),
            3,
            "a caret already inside the field leaves its held place alone"
        );
        assert_eq!(wrapped_field_revealing_line(3, 10, 3, 6), 4);
        assert_eq!(wrapped_field_revealing_line(3, 10, 3, 2), 2);
        for caret in 0..10 {
            let first = wrapped_field_revealing_line(4, 10, 3, caret);
            assert!(
                (first..first + 3).contains(&caret),
                "caret line {caret} must stand among the field's rows from {first}"
            );
            assert!(first <= 7, "and the field must never scroll past its end");
        }
    }
}
