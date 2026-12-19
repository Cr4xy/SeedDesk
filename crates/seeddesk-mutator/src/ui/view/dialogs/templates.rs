use super::*;
use crate::themed_text;
use crate::ui::view::panels_localization::{format as panel_format, text as panel_text};

const TEMPLATE_CARD_MAX_HEIGHT: i32 = 600;
const TEMPLATE_CARD_MARGIN: i32 = 24;
const TEMPLATE_CARD_PADDING: i32 = 24;
const TEMPLATE_ROW_GAP: i32 = 7;
pub(crate) fn template_name_text_size() -> f32 {
    themed_text(|typography| typography.dialogs.template_name)
}
const TEMPLATE_PREVIEW_GAP: i32 = 14;
const TEMPLATE_PREVIEW_STACKED_MAX_HEIGHT: i32 = 180;
const TEMPLATE_MESSAGE_SCROLLBAR_GAP: i32 = 6;
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TemplateChooserLayout {
    pub(crate) card: Area,
    /// Visible template rows and the independent delete control each carries.
    pub(crate) rows: Vec<(usize, Area, Area)>,
    /// The stable pane holding the field the highlighted or hovered
    /// template's message is written in. It is beside the rows at ordinary
    /// widths and below them in a narrow window.
    pub(crate) preview: Option<Area>,
    pub(crate) close: Area,
}

impl TemplateChooserLayout {
    pub(crate) fn retry(&self) -> Area {
        Area {
            x: self.close.x + self.close.width + 12,
            width: seeddesk_ui::appearance::metric(64),
            ..self.close
        }
    }

    /// The saved-message row under one point, including its independent
    /// Delete control, or no row when the point is in the message pane or
    /// the card's chrome.
    pub(crate) fn row_at(&self, position: (f64, f64)) -> Option<usize> {
        self.rows
            .iter()
            .find(|(_, row, _)| row.contains(position.0, position.1))
            .map(|(index, _, _)| *index)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TemplateNameLayout {
    pub(crate) card: Area,
    pub(crate) field: Area,
    pub(crate) save: Area,
    pub(crate) close: Area,
}

fn template_card(
    sidebar: i32,
    width: u32,
    height: u32,
    wanted_width: i32,
    wanted_height: i32,
) -> Area {
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let room_width = width.saturating_sub(sidebar);
    let card_width = wanted_width
        .min(room_width.saturating_sub(TEMPLATE_CARD_MARGIN * 2))
        .max(1);
    let card_height = wanted_height
        .min(height.saturating_sub(TEMPLATE_CARD_MARGIN * 2))
        .max(1);
    Area {
        x: sidebar + (room_width - card_width) / 2,
        y: (height - card_height) / 2,
        width: card_width,
        height: card_height,
    }
}

pub(crate) fn template_chooser_layout(
    sidebar: i32,
    width: u32,
    height: u32,
    first_visible: usize,
    template_count: usize,
) -> TemplateChooserLayout {
    let theme = mutator_theme();
    let spacing = &theme.spacing().dialogs;
    let button_height = theme.metric(spacing.template_dialog_button_height);
    let row_height = theme.metric(spacing.template_row_height);
    let delete_width = theme.metric(spacing.template_delete_width);
    let wanted_width = theme.metric(if template_count == 0 {
        spacing.template_card_width
    } else {
        spacing.template_chooser_card_width
    });
    let card = template_card(
        sidebar,
        width,
        height,
        wanted_width,
        TEMPLATE_CARD_MAX_HEIGHT,
    );
    let rows_top = card.y + 98;
    let close = Area {
        x: card.x + TEMPLATE_CARD_PADDING,
        y: card.y + card.height - TEMPLATE_CARD_PADDING - button_height,
        width: 92,
        height: button_height,
    };
    let body_bottom = (close.y - TEMPLATE_ROW_GAP).max(rows_top);
    let body_height = body_bottom.saturating_sub(rows_top);
    let body_width = card.width.saturating_sub(TEMPLATE_CARD_PADDING * 2).max(1);
    let minimum_preview_height =
        HOVER_CARD_PADDING * 2 + hover_card_heading_height() + hover_card_line_height();
    let (row_width, rows_room, preview) = if template_count > 0
        && body_height >= minimum_preview_height
        && body_width >= theme.metric(spacing.template_preview_side_by_side_width)
    {
        let row_width = body_width.saturating_sub(TEMPLATE_PREVIEW_GAP) / 2;
        let preview = Area {
            x: card.x + TEMPLATE_CARD_PADDING + row_width + TEMPLATE_PREVIEW_GAP,
            y: rows_top,
            width: body_width - row_width - TEMPLATE_PREVIEW_GAP,
            height: body_height,
        };
        (row_width, body_height, Some(preview))
    } else if template_count > 0
        && body_width >= HOVER_CARD_PADDING * 2 + 2
        && body_height
            >= row_height * 2 + TEMPLATE_ROW_GAP + TEMPLATE_PREVIEW_GAP + minimum_preview_height
    {
        let preview_height = body_height
            .saturating_mul(2)
            .saturating_div(5)
            .clamp(minimum_preview_height, TEMPLATE_PREVIEW_STACKED_MAX_HEIGHT);
        let rows_room = body_height - TEMPLATE_PREVIEW_GAP - preview_height;
        let preview = Area {
            x: card.x + TEMPLATE_CARD_PADDING,
            y: rows_top + rows_room + TEMPLATE_PREVIEW_GAP,
            width: body_width,
            height: preview_height,
        };
        (body_width, rows_room, Some(preview))
    } else {
        (body_width, body_height, None)
    };
    let capacity =
        usize::try_from((rows_room + TEMPLATE_ROW_GAP) / (row_height + TEMPLATE_ROW_GAP))
            .unwrap_or(0);
    let first_visible = first_visible.min(template_count.saturating_sub(capacity));
    let rows = (first_visible..template_count.min(first_visible.saturating_add(capacity)))
        .enumerate()
        .map(|(visible, index)| {
            let visible = i32::try_from(visible).unwrap_or(i32::MAX);
            let row = Area {
                x: card.x + TEMPLATE_CARD_PADDING,
                y: rows_top + visible * (row_height + TEMPLATE_ROW_GAP),
                width: row_width,
                height: row_height,
            };
            let delete = Area {
                x: row.x + row.width - delete_width - 6,
                y: row.y + 6,
                width: delete_width,
                height: row.height - 12,
            };
            (index, row, delete)
        })
        .collect();
    TemplateChooserLayout {
        card,
        rows,
        preview,
        close,
    }
}

pub(crate) fn template_name_layout(sidebar: i32, width: u32, height: u32) -> TemplateNameLayout {
    let theme = mutator_theme();
    let spacing = &theme.spacing().dialogs;
    let button_height = theme.metric(spacing.template_dialog_button_height);
    let card = template_card(
        sidebar,
        width,
        height,
        theme.metric(spacing.template_card_width),
        278,
    );
    let button_y = card.y + card.height - TEMPLATE_CARD_PADDING - button_height;
    let save_width = 112;
    let close_width = 92;
    TemplateNameLayout {
        card,
        field: Area {
            x: card.x + TEMPLATE_CARD_PADDING,
            y: card.y + 104,
            width: (card.width - TEMPLATE_CARD_PADDING * 2).max(1),
            height: theme.metric(spacing.template_field_height),
        },
        save: Area {
            x: card.x + card.width - TEMPLATE_CARD_PADDING - save_width,
            y: button_y,
            width: save_width,
            height: button_height,
        },
        close: Area {
            x: card.x + TEMPLATE_CARD_PADDING,
            y: button_y,
            width: close_width,
            height: button_height,
        },
    }
}

/// Route a press while the template dialog owns the content column; misses outside the card close
/// the popup without reaching the conversation behind it. The frontend separately keeps the sidebar
/// live, matching the model picker.
pub(crate) fn template_dialog_target(
    dialog: TemplateDialogView<'_>,
    position: (f64, f64),
    sidebar: i32,
    width: u32,
    height: u32,
) -> Option<ClickTarget> {
    let (x, y) = position;
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    match dialog {
        TemplateDialogView::Choosing {
            templates,
            first_visible,
            message,
            ..
        } => {
            let layout =
                template_chooser_layout(sidebar, width, height, first_visible, templates.len());
            for (index, row, delete) in layout.rows.iter().copied() {
                if delete.contains(x, y) {
                    return Some(ClickTarget::DeleteTemplate(index));
                }
                if row.contains(x, y) {
                    return Some(ClickTarget::UseTemplate(index));
                }
            }
            if message.is_some_and(|message| message.unsaved) && layout.retry().contains(x, y) {
                return Some(ClickTarget::RetryTemplateMessage);
            }
            if layout.close.contains(x, y) {
                return Some(ClickTarget::CloseTemplateDialog);
            }
            // The pane is the field a template's message is written in, but
            // only while it is showing one: with no message in it, it is the
            // card's own inert space.
            if let Some(preview) = layout.preview.filter(|_| message.is_some()) {
                if preview.contains(x, y) {
                    return Some(ClickTarget::TemplateMessageField);
                }
            }
            if layout.card.contains(x, y) {
                Some(ClickTarget::TemplateDialogCard)
            } else {
                Some(ClickTarget::DismissTemplateDialog)
            }
        }
        TemplateDialogView::Naming { .. } => {
            let layout = template_name_layout(sidebar, width, height);
            if layout.field.contains(x, y) {
                Some(ClickTarget::TemplateNameField)
            } else if layout.save.contains(x, y) {
                Some(ClickTarget::SaveTemplate)
            } else if layout.close.contains(x, y) {
                Some(ClickTarget::CloseTemplateDialog)
            } else if !layout.card.contains(x, y) {
                Some(ClickTarget::DismissTemplateDialog)
            } else {
                Some(ClickTarget::TemplateDialogCard)
            }
        }
    }
}

pub(crate) fn render_template_dialog(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    width: u32,
    height: u32,
    font: &Font,
    dialog: TemplateDialogView<'_>,
    caret_visible: bool,
) {
    let theme = mutator_theme();
    let palette = theme.palette();
    let typography = &theme.typography().dialogs;
    let title_size = theme.text(typography.title);
    let title_color = theme.color(palette.dialogs.title);
    let subtitle_size = theme.text(typography.subtitle);
    let subtitle_color = theme.color(palette.dialogs.subtitle);
    let button_label_size = theme.text(typography.template_button_label);
    let failure_color = theme.color(palette.transcript.failure_accent);
    veil_rect(
        canvas,
        sidebar,
        0,
        i32::try_from(width)
            .unwrap_or(i32::MAX)
            .saturating_sub(sidebar),
        i32::try_from(height).unwrap_or(i32::MAX),
        theme.veil(palette.card.veil),
    );
    let card = match dialog {
        TemplateDialogView::Choosing {
            templates,
            first_visible,
            ..
        } => template_chooser_layout(sidebar, width, height, first_visible, templates.len()).card,
        TemplateDialogView::Naming { .. } => template_name_layout(sidebar, width, height).card,
    };
    skins::on(canvas).dialog(card, &looks::card());
    match dialog {
        TemplateDialogView::Choosing {
            templates,
            highlighted,
            pointed,
            first_visible,
            message,
            error,
        } => {
            let layout =
                template_chooser_layout(sidebar, width, height, first_visible, templates.len());
            draw_text(
                canvas,
                font,
                card.x + TEMPLATE_CARD_PADDING,
                card.y + 42,
                panel_text("p0655"),
                title_size,
                title_color,
            );
            let explanation = error.unwrap_or(if templates.is_empty() {
                panel_text("p0656")
            } else {
                panel_text("p0657")
            });
            draw_fitted_text(
                canvas,
                font,
                card.x + TEMPLATE_CARD_PADDING,
                card.y + 69,
                explanation,
                card.width - TEMPLATE_CARD_PADDING * 2,
                subtitle_size,
                if error.is_some() {
                    failure_color
                } else {
                    subtitle_color
                },
            );
            let delete_width = theme.metric(theme.spacing().dialogs.template_delete_width);
            let row_name_size = theme.text(typography.template_row_name);
            let row_name_color = theme.color(palette.dialogs.template_row_name);
            let delete_label_size = theme.text(typography.template_delete_label);
            let delete_label_color = theme.color(palette.dialogs.template_delete_label);
            let disabled_fill = theme.color(palette.button.disabled);
            let disabled_text = theme.color(palette.button.on_disabled);
            let delete_look =
                looks::dialogs::template_delete().disabled(looks::color(disabled_fill));
            for (index, row, delete) in &layout.rows {
                let selected = highlighted == Some(*index);
                skins::on(canvas).card(
                    *row,
                    &looks::dialogs::template_row(),
                    State::REST.selected(selected),
                );
                if let Some(template) = templates.get(*index) {
                    draw_fitted_text(
                        canvas,
                        font,
                        row.x + 14,
                        row.y + 29,
                        &template.name,
                        row.width - delete_width - 40,
                        row_name_size,
                        row_name_color,
                    );
                }
                let read_only = templates[*index].read_only;
                draw_skinned_button(
                    canvas,
                    font,
                    *delete,
                    &delete_look,
                    State::REST.disabled(read_only),
                    delete.y + 21,
                    panel_text("p0514"),
                    delete_label_size,
                    if read_only {
                        disabled_text
                    } else {
                        delete_label_color
                    },
                );
            }
            if let Some(preview) = layout.preview {
                let shown = template_preview_index(templates.len(), highlighted, pointed)
                    .and_then(|index| templates.get(index));
                if let Some(message) =
                    message.filter(|message| shown.is_some_and(|shown| shown.name == message.name))
                {
                    render_template_message(canvas, font, preview, message, caret_visible);
                }
            }
            let button_look = looks::dialogs::template_button();
            let chooser_label_color = theme.color(palette.dialogs.template_chooser_button_label);
            draw_skinned_button(
                canvas,
                font,
                layout.close,
                &button_look,
                State::REST,
                layout.close.y + 23,
                panel_text("p0295"),
                button_label_size,
                chooser_label_color,
            );
            let retry = layout.retry();
            let unsaved = message.is_some_and(|message| message.unsaved);
            draw_skinned_button(
                canvas,
                font,
                retry,
                &button_look,
                State::REST.disabled(!unsaved),
                retry.y + 23,
                panel_text("p0658"),
                button_label_size,
                if unsaved {
                    chooser_label_color
                } else {
                    theme.color(palette.dialogs.template_retry_disabled)
                },
            );
            if !templates.is_empty() && !layout.rows.is_empty() {
                let visible_end = layout
                    .rows
                    .last()
                    .map_or(first_visible, |(index, _, _)| index.saturating_add(1));
                let keys = if unsaved {
                    panel_text("p0659")
                } else if message.is_some_and(|message| message.writing) {
                    panel_text("p0660")
                } else {
                    panel_text("p0661")
                };
                let position = panel_format(
                    "p0662",
                    &[
                        ("value0", &format!("{}", first_visible.saturating_add(1))),
                        ("value1", &format!("{}", visible_end)),
                        ("value2", &format!("{}", templates.len())),
                        ("keys", keys),
                    ],
                );
                let hint_size = theme.text(typography.template_hint);
                draw_text_right_aligned(
                    canvas,
                    font,
                    card.x + card.width - TEMPLATE_CARD_PADDING,
                    layout.close.y + 23,
                    &fit_text_prefix(
                        font,
                        &position,
                        card.width
                            - TEMPLATE_CARD_PADDING * 2
                            - layout.close.width
                            - retry.width
                            - 24,
                        hint_size,
                    ),
                    hint_size,
                    theme.color(palette.dialogs.template_hint),
                );
            }
        }
        TemplateDialogView::Naming { name, error } => {
            let layout = template_name_layout(sidebar, width, height);
            let name_size = theme.text(typography.template_name);
            draw_text(
                canvas,
                font,
                card.x + TEMPLATE_CARD_PADDING,
                card.y + 42,
                panel_text("p0663"),
                title_size,
                title_color,
            );
            draw_text(
                canvas,
                font,
                card.x + TEMPLATE_CARD_PADDING,
                card.y + 70,
                panel_text("p0664"),
                subtitle_size,
                subtitle_color,
            );
            skins::on(canvas).field(
                layout.field,
                &looks::dialogs::template_name_field(),
                State::REST.focused(true),
            );
            let text_left = layout.field.x + 13;
            let text_room = (layout.field.width - 26).max(1);
            if name.text().is_empty() {
                draw_text(
                    canvas,
                    font,
                    text_left,
                    layout.field.y + 27,
                    &crate::fit_text_prefix_at_word(
                        font,
                        panel_text("p0665"),
                        text_room,
                        name_size,
                    ),
                    name_size,
                    theme.color(palette.dialogs.template_name_placeholder),
                );
            }
            crate::ui::paint::text_layout::paint_editor(
                canvas,
                font,
                name,
                Area {
                    x: text_left,
                    y: layout.field.y + 11,
                    width: text_room,
                    height: 20,
                },
                layout.field.y + 27,
                name_size,
                theme.color(palette.dialogs.template_name),
                caret_visible,
            );
            if let Some(error) = error {
                draw_fitted_text(
                    canvas,
                    font,
                    card.x + TEMPLATE_CARD_PADDING,
                    layout.field.y + layout.field.height + 25,
                    error,
                    card.width - TEMPLATE_CARD_PADDING * 2,
                    theme.text(typography.template_error),
                    failure_color,
                );
            }
            let naming_label_color = theme.color(palette.dialogs.template_naming_button_label);
            for (area, label, look) in [
                (
                    layout.close,
                    panel_text("p0295"),
                    looks::dialogs::template_button(),
                ),
                (
                    layout.save,
                    panel_text("p0060"),
                    looks::dialogs::template_save(),
                ),
            ] {
                draw_skinned_button(
                    canvas,
                    font,
                    area,
                    &look,
                    State::REST,
                    area.y + 23,
                    label,
                    button_label_size,
                    naming_label_color,
                );
            }
        }
    }
}

/// The row the pointer last rested on answers which message the pane reads,
/// while the keyboard highlight remains the fallback and still owns Enter.
pub(crate) fn template_preview_index(
    template_count: usize,
    highlighted: Option<usize>,
    pointed: Option<usize>,
) -> Option<usize> {
    pointed
        .filter(|index| *index < template_count)
        .or_else(|| highlighted.filter(|index| *index < template_count))
}

/// Layout for the template message field. Wrap width always reserves the trailing scrollbar column
/// so gaining or losing the thumb never rewraps text or covers characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TemplateMessageLayout {
    pub(crate) pane: Area,
    pub(crate) left: i32,
    pub(crate) top: i32,
    pub(crate) width: i32,
    pub(crate) rows: usize,
}

pub(crate) fn template_message_layout(pane: Area) -> TemplateMessageLayout {
    let top = pane.y + HOVER_CARD_PADDING + hover_card_heading_height();
    TemplateMessageLayout {
        pane,
        left: pane.x + HOVER_CARD_PADDING,
        top,
        width: (pane.width
            - HOVER_CARD_PADDING * 2
            - scrollbar_width()
            - TEMPLATE_MESSAGE_SCROLLBAR_GAP)
            .max(1),
        rows: usize::try_from(
            (pane.y + pane.height - HOVER_CARD_PADDING - top) / hover_card_line_height(),
        )
        .unwrap_or(0)
        .max(1),
    }
}

impl TemplateMessageLayout {
    /// The rows `text` wraps into in this field: the rows it draws, scrolls
    /// through, and places its caret on. This one-shot reference is used by
    /// tests to compare the incremental field's completed layout.
    #[cfg(test)]
    pub(crate) fn lines(&self, font: &Font, text: &str) -> Vec<Range<usize>> {
        let advance = crate::DraftLayoutAdvance::sized(font, hover_card_text_size(), &[]);
        wrap_offsets(text, self.width as f32, |character| {
            advance.width(character)
        })
    }

    pub(crate) fn first_line(&self, scroll: usize, lines: usize) -> usize {
        wrapped_field_first_line(scroll, lines, self.rows)
    }

    /// The scrollbar in the field's trailing column. Wrapped rows are its
    /// units, matching both the wheel and the vertical caret keys.
    pub(crate) fn scrollbar(&self, lines: usize, scroll: usize) -> Scrollbar {
        Scrollbar {
            x: self.pane.x + self.pane.width - HOVER_CARD_PADDING - scrollbar_width(),
            track_top: self.top,
            track_height: (self.pane.y + self.pane.height - HOVER_CARD_PADDING - self.top).max(0),
            total: i64::try_from(lines).unwrap_or(i64::MAX),
            visible: i64::try_from(self.rows).unwrap_or(i64::MAX),
            offset: i64::try_from(self.first_line(scroll, lines)).unwrap_or(i64::MAX),
        }
    }

    pub(crate) fn cached_caret_at(
        &self,
        geometry: &crate::DraftGeometry,
        scroll: usize,
        position: (f64, f64),
    ) -> (seeddesk_ui::text_layout::Caret, usize) {
        let first = self.first_line(scroll, geometry.lines.len());
        let row = ((position.1 - f64::from(self.top)) / f64::from(hover_card_line_height()))
            .floor()
            .clamp(0.0, self.rows.saturating_sub(1) as f64) as usize;
        let line = geometry
            .lines
            .get(
                first
                    .saturating_add(row)
                    .min(geometry.lines.len().saturating_sub(1)),
            )
            .cloned()
            .unwrap_or(0..0);
        (
            geometry.caret_at_x(&line, (position.0 - f64::from(self.left)) as f32),
            line.start,
        )
    }

    /// Returns (byte_offset, row_start_byte) for a point in the scrolled view. Clamps points above
    /// or below visible rows to the first or last visible row so drag-selection sweeps stay along
    /// the exited edge.
    #[cfg(test)]
    pub(crate) fn byte_at(
        &self,
        font: &Font,
        text: &str,
        lines: &[Range<usize>],
        scroll: usize,
        position: (f64, f64),
    ) -> (usize, usize) {
        let first = self.first_line(scroll, lines.len());
        let row = ((position.1 - f64::from(self.top)) / f64::from(hover_card_line_height()))
            .floor()
            .clamp(0.0, self.rows.saturating_sub(1) as f64) as usize;
        let line = lines
            .get(first.saturating_add(row).min(lines.len().saturating_sub(1)))
            .cloned()
            .unwrap_or(0..0);
        let advance = crate::DraftLayoutAdvance::sized(font, hover_card_text_size(), &[]);
        let byte = line.start
            + byte_offset_at_x(
                &text[line.clone()],
                (position.0 - f64::from(self.left)) as f32,
                |character| advance.width(character),
            );
        (byte, line.start)
    }
}

fn render_template_message(
    canvas: &mut Canvas<'_>,
    font: &Font,
    pane: Area,
    message: TemplateMessageView<'_>,
    caret_visible: bool,
) {
    render_wrapped_field(
        canvas,
        font,
        WrappedFieldView {
            layout: template_message_layout(pane),
            cache: message.layout,
            editor: message.editor,
            scroll: message.scroll,
            line_start: message.line_start,
            focused: message.writing,
        },
        caret_visible,
        WrappedFieldWords {
            heading: panel_text("p0666"),
            placeholder: panel_text("p0667"),
            failed: panel_text("p0668"),
            loading: panel_text("p0669"),
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    fn message_view<'a>(
        name: &'a str,
        editor: &'a Editor,
        writing: bool,
        layout: &'a crate::CachedTextLayout,
    ) -> TemplateMessageView<'a> {
        TemplateMessageView {
            layout,
            unsaved: false,
            name,
            editor,
            scroll: 0,
            line_start: None,
            writing,
        }
    }

    fn center(area: Area) -> (f64, f64) {
        (
            f64::from(area.x + area.width / 2),
            f64::from(area.y + area.height / 2),
        )
    }

    #[test]
    fn template_cards_route_rows_delete_cancel_and_the_surrounding_shade_apart() {
        let templates = vec![
            ChatTemplate {
                read_only: false,
                name: "Performance".to_owned(),
                text: "Measure the tests".to_owned(),
            },
            ChatTemplate {
                read_only: false,
                name: "Dependencies".to_owned(),
                text: "Review updates".to_owned(),
            },
        ];
        let sidebar = 300;
        let width = 1_200;
        let height = 800;
        let layout = template_chooser_layout(sidebar, width, height, 0, templates.len());
        let (_, first_row, first_delete) = layout.rows[0];
        let row_text = (f64::from(first_row.x + 12), f64::from(first_row.y + 12));
        let editor = Editor::with_text(templates[1].text.clone());
        let cache = crate::CachedTextLayout::default();
        let choosing = TemplateDialogView::Choosing {
            templates: &templates,
            highlighted: Some(0),
            pointed: Some(1),
            first_visible: 0,
            message: Some(message_view(&templates[1].name, &editor, false, &cache)),
            error: None,
        };

        assert_eq!(
            template_dialog_target(choosing, row_text, sidebar, width, height),
            Some(ClickTarget::UseTemplate(0))
        );
        assert_eq!(
            template_dialog_target(choosing, center(first_delete), sidebar, width, height),
            Some(ClickTarget::DeleteTemplate(0))
        );
        assert_eq!(layout.row_at(center(first_delete)), Some(0));
        assert_eq!(
            template_dialog_target(choosing, center(layout.close), sidebar, width, height),
            Some(ClickTarget::CloseTemplateDialog)
        );
        // The pane shows the pointed row's message, so a press on it is a
        // press in the field that message is written in rather than on the
        // card's inert space.
        assert_eq!(
            template_dialog_target(
                choosing,
                center(layout.preview.expect("the ordinary card has a preview")),
                sidebar,
                width,
                height,
            ),
            Some(ClickTarget::TemplateMessageField)
        );
        assert!(!ClickTarget::TemplateMessageField.is_button());
        assert_eq!(layout.row_at(center(layout.preview.unwrap())), None);
        let heading = (
            f64::from(layout.preview.unwrap().x + 4),
            f64::from(layout.preview.unwrap().y + 4),
        );
        assert_eq!(
            template_dialog_target(choosing, heading, sidebar, width, height),
            Some(ClickTarget::TemplateMessageField),
            "the pane's heading is part of the field a press may start in"
        );
        let idle = TemplateDialogView::Choosing {
            templates: &templates,
            highlighted: None,
            pointed: None,
            first_visible: 0,
            message: None,
            error: None,
        };
        assert_eq!(
            template_dialog_target(
                idle,
                center(layout.preview.unwrap()),
                sidebar,
                width,
                height
            ),
            Some(ClickTarget::TemplateDialogCard),
            "a pane showing no message is the card's inert space"
        );
        assert_eq!(
            template_dialog_target(
                choosing,
                (f64::from(sidebar + 2), 2.0),
                sidebar,
                width,
                height
            ),
            Some(ClickTarget::DismissTemplateDialog)
        );
        assert!(ClickTarget::CloseTemplateDialog.is_button());
        assert!(!ClickTarget::DismissTemplateDialog.is_button());

        let name = Editor::default();
        let naming = TemplateDialogView::Naming {
            name: &name,
            error: None,
        };
        let name_layout = template_name_layout(sidebar, width, height);
        assert_eq!(
            template_dialog_target(naming, center(name_layout.field), sidebar, width, height),
            Some(ClickTarget::TemplateNameField)
        );
        assert_eq!(
            template_dialog_target(naming, center(name_layout.save), sidebar, width, height),
            Some(ClickTarget::SaveTemplate)
        );
        assert_eq!(
            template_dialog_target(naming, center(name_layout.close), sidebar, width, height),
            Some(ClickTarget::CloseTemplateDialog)
        );
        assert_eq!(
            template_dialog_target(
                naming,
                (
                    f64::from(name_layout.card.x + 12),
                    f64::from(name_layout.card.y + 12),
                ),
                sidebar,
                width,
                height,
            ),
            Some(ClickTarget::TemplateDialogCard)
        );
        assert!(!ClickTarget::TemplateDialogCard.is_button());
    }

    #[test]
    fn a_template_card_too_short_for_a_row_exposes_no_hidden_row_target() {
        let templates = [ChatTemplate {
            read_only: false,
            name: "Performance".to_owned(),
            text: "Measure the tests".to_owned(),
        }];
        let layout = template_chooser_layout(300, 640, 120, 0, templates.len());
        assert!(layout.rows.is_empty());
        let dialog = TemplateDialogView::Choosing {
            templates: &templates,
            highlighted: Some(0),
            pointed: None,
            first_visible: 0,
            message: None,
            error: None,
        };
        assert_eq!(
            template_dialog_target(dialog, center(layout.card), 300, 640, 120),
            Some(ClickTarget::TemplateDialogCard)
        );
    }

    #[test]
    fn the_template_preview_sits_beside_rows_or_below_them_without_covering_controls() {
        let ordinary = template_chooser_layout(230, 980, 720, 0, 8);
        let ordinary_preview = ordinary.preview.expect("ordinary width has a preview");
        assert_eq!(ordinary.rows.len(), 8);
        assert!(ordinary
            .rows
            .iter()
            .all(|(_, row, _)| row.x + row.width < ordinary_preview.x));

        let narrow = template_chooser_layout(280, 640, 480, 0, 8);
        let narrow_preview = narrow.preview.expect("narrow width stacks the preview");
        assert!(narrow
            .rows
            .iter()
            .all(|(_, row, _)| row.y + row.height < narrow_preview.y));

        for layout in [ordinary, narrow] {
            let preview = layout.preview.unwrap();
            assert!(layout
                .card
                .contains(f64::from(preview.x), f64::from(preview.y)));
            assert!(layout.card.contains(
                f64::from(preview.x + preview.width - 1),
                f64::from(preview.y + preview.height - 1),
            ));
            assert!(preview.y + preview.height < layout.close.y);
        }
    }

    fn drawn_dialog(
        dialog: TemplateDialogView<'_>,
        sidebar: i32,
        width: i32,
        height: i32,
        caret_visible: bool,
    ) -> Vec<Vec<(u8, u8, u8)>> {
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        let mut canvas = Canvas::over(&mut pixels, width, height, 1.0);
        render_template_dialog(
            &mut canvas,
            sidebar,
            u32::try_from(width).unwrap(),
            u32::try_from(height).unwrap(),
            &test_font(),
            dialog,
            caret_visible,
        );
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| {
                        let index = ((y * width + x) * 4) as usize;
                        (pixels[index + 2], pixels[index + 1], pixels[index])
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn the_pointed_row_is_the_message_the_pane_shows() {
        assert_eq!(template_preview_index(3, Some(0), Some(2)), Some(2));
        assert_eq!(template_preview_index(3, Some(1), Some(8)), Some(1));
        assert_eq!(template_preview_index(0, Some(0), None), None);
    }

    #[test]
    fn the_message_field_wraps_whole_messages_inside_its_scrollbar_column() {
        let font = test_font();
        let pane = Area {
            x: 500,
            y: 200,
            width: 300,
            height: 200,
        };
        let layout = template_message_layout(pane);
        assert_eq!(layout.left, pane.x + HOVER_CARD_PADDING);
        assert_eq!(
            layout.top,
            pane.y + HOVER_CARD_PADDING + hover_card_heading_height()
        );
        let bar = layout.scrollbar(100, 0);
        assert!(
            layout.left + layout.width < bar.x,
            "the text leaves the scrollbar's column clear"
        );
        assert!(bar.x + scrollbar_width() <= pane.x + pane.width);
        assert!(
            layout.top + i32::try_from(layout.rows).unwrap() * hover_card_line_height()
                <= pane.y + pane.height,
            "every row the field shows fits inside the pane"
        );

        // A message far longer than any preview ever showed is laid out
        // whole: the field writes the template, not the beginning of it.
        let long = "A line of the saved message. ".repeat(4_000);
        let lines = layout.lines(&font, &long);
        assert_eq!(lines.last().unwrap().end, long.len());
        assert!(lines.len() > layout.rows);
        assert_eq!(
            layout.first_line(usize::MAX, lines.len()),
            lines.len() - layout.rows,
            "the field never scrolls past its last row"
        );
    }

    #[test]
    fn the_message_field_maps_a_point_to_the_row_and_character_under_it() {
        let font = test_font();
        let pane = Area {
            x: 500,
            y: 200,
            width: 300,
            height: 200,
        };
        let layout = template_message_layout(pane);
        let text = "First line\nSecond line";
        let lines = layout.lines(&font, text);
        assert_eq!(lines, [0..10, 11..22]);
        let left = f64::from(layout.left);
        let top = f64::from(layout.top);
        // Left of the text is the start of its row, and the heading above the
        // first row reaches that row, so a press begun there takes its start.
        assert_eq!(
            layout.byte_at(&font, text, &lines, 0, (left - 5.0, top + 2.0)),
            (0, 0)
        );
        assert_eq!(
            layout.byte_at(
                &font,
                text,
                &lines,
                0,
                (left - 5.0, f64::from(pane.y) + 1.0)
            ),
            (0, 0)
        );
        assert_eq!(
            layout.byte_at(&font, text, &lines, 0, (left + 10_000.0, top + 1_000.0)),
            (text.len(), 11)
        );
        // The second row starts one row height down, and a point past the
        // midpoint of its first character is the boundary after it.
        let first = f64::from(character_advance(&font, hover_card_text_size())('S'));
        assert_eq!(
            layout.byte_at(
                &font,
                text,
                &lines,
                0,
                (
                    left + first * 0.75,
                    top + f64::from(hover_card_line_height()) + 1.0
                )
            ),
            (12, 11)
        );
        // A field showing every row cannot be held away from its first.
        assert!(layout.rows >= 2);
        assert_eq!(
            layout.byte_at(&font, text, &lines, 1, (left - 5.0, top + 2.0)),
            (0, 0)
        );
    }

    #[test]
    fn the_message_field_paints_its_selection_and_its_caret_while_written_in() {
        let templates = vec![ChatTemplate {
            read_only: false,
            name: "Performance".to_owned(),
            text: "First line\nSecond line".to_owned(),
        }];
        let (sidebar, width, height) = (300, 1_200, 800);
        let layout = template_chooser_layout(
            sidebar,
            u32::try_from(width).unwrap(),
            u32::try_from(height).unwrap(),
            0,
            templates.len(),
        );
        let field = template_message_layout(layout.preview.expect("the ordinary card has a pane"));
        let mut editor = Editor::with_text(templates[0].text.clone());
        editor.place_caret(0, false);
        editor.place_caret(5, true);
        let rgb = |color: Color| (color.0, color.1, color.2);
        let column = (field.left + 1) as usize;
        let first_row = (field.top + 1) as usize;
        let second_row = first_row + hover_card_line_height() as usize;
        let cache = crate::CachedTextLayout::default();
        fn dialog<'a>(
            templates: &'a [ChatTemplate],
            editor: &'a Editor,
            writing: bool,
            cache: &'a crate::CachedTextLayout,
        ) -> TemplateDialogView<'a> {
            TemplateDialogView::Choosing {
                templates,
                highlighted: Some(0),
                pointed: None,
                first_visible: 0,
                message: Some(message_view("Performance", editor, writing, cache)),
                error: None,
            }
        }
        let pixels = drawn_dialog(
            dialog(&templates, &editor, true, &cache),
            sidebar,
            width,
            height,
            true,
        );
        assert_eq!(
            pixels[first_row][column],
            rgb(selection_color()),
            "the selected row is not painted"
        );
        assert_ne!(
            pixels[second_row][column],
            rgb(selection_color()),
            "a row the selection never reached was painted"
        );
        let past = (field.left
            + text_width(&test_font(), "First line", hover_card_text_size()).round() as i32
            + 2) as usize;
        assert_ne!(
            pixels[first_row][past],
            rgb(selection_color()),
            "the selection was painted past the text it covered"
        );

        // The caret stands where the editor's caret is, and only while the
        // keyboard writes in the field.
        let mut placed = Editor::with_text(templates[0].text.clone());
        placed.place_caret(11, false);
        let caret = rgb(themed(|palette| palette.dialogs.field_caret));
        let writing = drawn_dialog(
            dialog(&templates, &placed, true, &cache),
            sidebar,
            width,
            height,
            true,
        );
        assert_eq!(writing[second_row + 2][field.left as usize], caret);
        let choosing = drawn_dialog(
            dialog(&templates, &placed, false, &cache),
            sidebar,
            width,
            height,
            true,
        );
        assert_ne!(choosing[second_row + 2][field.left as usize], caret);
        assert_eq!(
            writing[field.pane.y as usize][(field.pane.x + field.pane.width / 2) as usize],
            rgb(themed(|palette| palette.dialogs.field_focus_edge))
        );
        assert_ne!(
            choosing[field.pane.y as usize][(field.pane.x + field.pane.width / 2) as usize],
            rgb(themed(|palette| palette.dialogs.field_focus_edge))
        );

        // A field left over from another template is never drawn as this
        // one's message.
        let stale = TemplateDialogView::Choosing {
            templates: &templates,
            highlighted: Some(0),
            pointed: None,
            first_visible: 0,
            message: Some(message_view("Something else", &editor, true, &cache)),
            error: None,
        };
        let stale = drawn_dialog(stale, sidebar, width, height, true);
        assert_ne!(stale[first_row][column], rgb(selection_color()));
    }
}
