use super::*;
use crate::ui::view::panels_localization::text as panel_text;
use crate::{themed_metric, themed_text};

/// How many wrapped lines the description field shows at once. A longer
/// description scrolls inside the field.
const NEW_APP_DESCRIPTION_ROWS: i32 = 3;
pub(crate) const NEW_APP_FIELD_PADDING: i32 = 8;
pub(crate) fn new_app_line_height() -> i32 {
    themed_metric(|spacing| spacing.dialogs.new_app_line_height)
}
pub(crate) fn new_app_description_height() -> i32 {
    NEW_APP_FIELD_PADDING * 2 + new_app_line_height() * NEW_APP_DESCRIPTION_ROWS
}
/// The gap between the description field's right edge and its scrollbar, and
/// the gap below and above the track. The text leaves this track and its grip
/// clear whether or not the description is long enough to draw a thumb.
const NEW_APP_SCROLLBAR_INSET: i32 = 8;
pub(in crate::ui::view) const NEW_APP_INTERACTIVE_GAP: i32 = 12;
#[cfg(test)]
pub(crate) fn new_app_interactive_height() -> i32 {
    themed_metric(|spacing| spacing.dialogs.new_app_interactive_height)
}
pub(crate) const NEW_APP_INTERACTIVE_BOX: i32 = 16;
/// Clear space under the form, before the model tiles begin.
pub(in crate::ui::view) const NEW_APP_FORM_BOTTOM_GAP: i32 = 20;
/// How much taller than the ordinary picker's option band the New App form
/// makes the card, which is exactly the room the form takes above the tiles.
pub(in crate::ui::view) fn new_app_form_height() -> i32 {
    let theme = mutator_theme();
    let spacing = &theme.spacing().dialogs;
    theme.metric(spacing.new_app_form_top) - theme.metric(spacing.picker_options_top)
        + theme.metric(spacing.new_app_title_height)
        + theme.metric(spacing.new_app_field_gap)
        + NEW_APP_FIELD_PADDING * 2
        + theme.metric(spacing.new_app_line_height) * NEW_APP_DESCRIPTION_ROWS
        + NEW_APP_INTERACTIVE_GAP
        + theme.metric(spacing.new_app_interactive_height)
        + NEW_APP_FORM_BOTTOM_GAP
}
/// The band the New App card keeps below its tiles for the Create control and
/// the refusal beside it, over and above the footer every picker draws its
/// key hint in.
pub(in crate::ui::view) const NEW_APP_FOOTER_EXTRA: i32 = 44;
/// How far above its field a New App label's baseline sits.
const NEW_APP_LABEL_RISE: i32 = 8;
/// The clear space between the location box and the title field beside it.
pub(in crate::ui::view) const NEW_APP_LOCATION_GAP: i32 = 12;
const NEW_APP_LOCATION_LIST_DROP: i32 = 2;
/// The clear space a New App field keeps left and right of its text.
pub(crate) const NEW_APP_TEXT_INSET: i32 = 12;
pub(crate) fn new_app_field_text_size() -> f32 {
    themed_text(|typography| typography.dialogs.new_app_field)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NewAppFormLayout {
    pub(crate) location: Area,
    pub(crate) title: Area,
    pub(crate) description: Area,
    /// The interactive-session row under the description. It spans the whole
    /// grid, so the box, its label, and the line explaining what it does are
    /// one target rather than three.
    pub(crate) interactive: Area,
    /// The control that starts the chat, which the tiles no longer do while
    /// a form stands over them.
    pub(crate) create: Area,
}

impl NewAppFormLayout {
    pub(crate) fn field(&self, field: NewAppField) -> Option<Area> {
        match field {
            NewAppField::Title => Some(self.title),
            NewAppField::Description => Some(self.description),
            NewAppField::Location | NewAppField::Interactive | NewAppField::Models => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NewAppLocationListLayout {
    pub(crate) card: Area,
    /// Every row shown, top to bottom, by the place in the form's locations
    /// it offers.
    pub(crate) rows: Vec<(usize, Area)>,
}

impl NewAppLocationListLayout {
    pub(crate) fn row_at(&self, position: (f64, f64)) -> Option<usize> {
        popup_menu_item_at(self.rows.clone(), position)
    }
}

/// Visible rows for count places in a height-px window; up to 32 asset repositories can be
/// configured, with overflow scrolled automatically via keyboard highlight.
pub(crate) fn new_app_location_list_rows(count: usize, height: u32) -> usize {
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let room = (height - CHAT_MENU_MARGIN * 2 - CHAT_MENU_PADDING * 2) / chat_menu_item_height();
    count.min(usize::try_from(room.max(1)).unwrap_or(1)).max(1)
}

pub(crate) fn new_app_location_list_layout(
    anchor: Area,
    count: usize,
    first: usize,
    width: u32,
    height: u32,
) -> NewAppLocationListLayout {
    let theme = mutator_theme();
    let list_width = theme.metric(theme.spacing().dialogs.new_app_location_list_width);
    let visible = new_app_location_list_rows(count, height);
    let first = first.min(count.saturating_sub(visible));
    let shown = (first..first + visible.min(count)).collect::<Vec<_>>();
    let (card, rows) = popup_menu_layout(
        (
            anchor.x,
            anchor.y + anchor.height + NEW_APP_LOCATION_LIST_DROP,
        ),
        &shown,
        anchor.width.max(list_width),
        width,
        height,
    );
    NewAppLocationListLayout { card, rows }
}

pub(crate) fn new_app_description_rows(height: i32) -> usize {
    usize::try_from(
        (height - NEW_APP_FIELD_PADDING * 2)
            .checked_div(new_app_line_height())
            .unwrap_or(1)
            .max(1),
    )
    .unwrap_or(1)
}

/// Horizontal text width shared by wrapping, caret placement, and click mapping. Description always
/// reserves the scrollbar column so appearing/disappearing thumbs never rewrap text or overlap
/// characters.
pub(crate) fn new_app_field_text_width(field: Area, kind: NewAppField) -> i32 {
    let trailing = if kind == NewAppField::Description {
        NEW_APP_TEXT_INSET + scrollbar_width() + NEW_APP_SCROLLBAR_INSET
    } else {
        NEW_APP_TEXT_INSET
    };
    (field.width - NEW_APP_TEXT_INSET - trailing).max(1)
}

#[cfg(test)]
pub(crate) fn new_app_description_lines(font: &Font, text: &str, width: i32) -> Vec<Range<usize>> {
    wrap_offsets(
        text,
        width as f32,
        character_advance(font, new_app_field_text_size()),
    )
}

/// The scrollbar inside a New App description field. Wrapped lines are its
/// units, matching both the wheel and the vertical caret keys.
pub(crate) fn new_app_description_scrollbar(field: Area, lines: usize, scroll: usize) -> Scrollbar {
    let rows = new_app_description_rows(field.height);
    Scrollbar {
        x: field.x + (field.width - scrollbar_width() - NEW_APP_SCROLLBAR_INSET).max(0),
        track_top: field.y + NEW_APP_SCROLLBAR_INSET,
        track_height: (field.height - NEW_APP_SCROLLBAR_INSET * 2).max(0),
        total: i64::try_from(lines).unwrap_or(i64::MAX),
        visible: i64::try_from(rows).unwrap_or(i64::MAX),
        offset: i64::try_from(wrapped_field_first_line(scroll, lines, rows)).unwrap_or(i64::MAX),
    }
}

pub(in crate::ui::view) fn render_new_app_form(
    canvas: &mut Canvas<'_>,
    font: &Font,
    card: Area,
    form: &NewAppForm,
    layout: NewAppFormLayout,
    caret_visible: bool,
) {
    let theme = mutator_theme();
    let palette = theme.palette();
    let typography = &theme.typography().dialogs;
    let label_size = theme.text(typography.new_app_label);
    let label_color = theme.color(palette.dialogs.new_app_label);
    let field_size = theme.text(typography.new_app_field);
    let placeholder_color = theme.color(palette.field.placeholder);
    for (field, area, label, placeholder) in [
        (
            NewAppField::Title,
            layout.title,
            panel_text("p0687"),
            panel_text("p0688"),
        ),
        (
            NewAppField::Description,
            layout.description,
            panel_text("p0689"),
            panel_text("p0690"),
        ),
    ] {
        let focused = form.focus == field;
        draw_text(
            canvas,
            font,
            area.x,
            area.y - NEW_APP_LABEL_RISE,
            label,
            label_size,
            label_color,
        );
        render_new_app_field_box(canvas, area, focused);
        let editor = match form.editor(field) {
            Some(editor) => editor,
            None => continue,
        };
        let text_left = area.x + NEW_APP_TEXT_INSET;
        let text_width_limit = new_app_field_text_width(area, field);
        if editor.text().is_empty() {
            draw_fitted_text(
                canvas,
                font,
                text_left,
                area.y + NEW_APP_FIELD_PADDING + 14,
                placeholder,
                text_width_limit,
                field_size,
                placeholder_color,
            );
        }
        let caret = focused && caret_visible;
        match field {
            NewAppField::Description => {
                render_new_app_description(canvas, font, form, area, text_width_limit, caret)
            }
            _ => render_new_app_title(
                canvas,
                font,
                &theme,
                editor,
                area,
                text_left,
                text_width_limit,
                caret,
            ),
        }
    }
    render_new_app_location(canvas, font, form, layout.location);
    render_new_app_interactive(canvas, font, card, form, layout.interactive);
    // Create stands in one colour however the form is read: Enter carries it
    // out from any part of the card, so nothing about it depends on where the
    // keyboard happens to be.
    draw_skinned_button(
        canvas,
        font,
        layout.create,
        &looks::dialogs::new_app_create(),
        State::REST,
        layout.create.y + layout.create.height / 2 + 5,
        panel_text("p0691"),
        theme.text(typography.new_app_create_label),
        theme.color(palette.dialogs.new_app_create_label),
    );
    if let Some(error) = &form.error {
        draw_fitted_text(
            canvas,
            font,
            card.x + PICKER_PADDING,
            layout.create.y + layout.create.height / 2 + 4,
            error,
            (layout.create.x - card.x - PICKER_PADDING * 2).max(1),
            theme.text(typography.new_app_error),
            theme.color(palette.dialogs.new_app_error),
        );
    }
}

fn render_new_app_field_box(canvas: &mut Canvas<'_>, area: Area, focused: bool) {
    skins::on(canvas).field(
        area,
        &looks::dialogs::new_app_field(focused),
        State::REST.focused(focused),
    );
}

/// Draws the location box at the head of the title row; stays focus-outlined while focused or while
/// its dropdown list is open.
pub(crate) fn render_new_app_location(
    canvas: &mut Canvas<'_>,
    font: &Font,
    form: &NewAppForm,
    area: Area,
) {
    let theme = mutator_theme();
    let palette = theme.palette();
    let typography = &theme.typography().dialogs;
    draw_text(
        canvas,
        font,
        area.x,
        area.y - NEW_APP_LABEL_RISE,
        panel_text("p0692"),
        theme.text(typography.new_app_label),
        theme.color(palette.dialogs.new_app_label),
    );
    render_new_app_field_box(
        canvas,
        area,
        form.focus == NewAppField::Location || form.location_list.is_some(),
    );
    let chevron = seeddesk_ui::appearance::metric(8);
    let chevron_left = area.x + area.width - NEW_APP_TEXT_INSET - chevron;
    draw_fitted_text(
        canvas,
        font,
        area.x + NEW_APP_TEXT_INSET,
        area.y + NEW_APP_FIELD_PADDING + 14,
        form.chosen_location().label(),
        (chevron_left - area.x - NEW_APP_TEXT_INSET - 6).max(1),
        theme.text(typography.new_app_field),
        theme.color(palette.field.text),
    );
    draw_chevron(
        canvas,
        chevron_left,
        area.y + area.height / 2,
        true,
        theme.color(palette.dialogs.new_app_chevron),
        area.y,
        area.y + area.height,
    );
}

/// Draws the location dropdown popup with the selected place ticked and place kind beside each
/// name; pointer hover takes highlight precedence over keyboard selection.
pub(in crate::ui::view) fn render_new_app_location_list(
    canvas: &mut Canvas<'_>,
    font: &Font,
    form: &NewAppForm,
    layout: &NewAppLocationListLayout,
    hovered: Option<usize>,
) {
    let theme = mutator_theme();
    let kind_color = theme.color(theme.palette().dialogs.new_app_location_kind);
    let kind_size = theme.text(theme.typography().dialogs.new_app_location_kind);
    let menu_baseline = chat_menu_text_baseline();
    let menu_size = chat_menu_text_size();
    let menu_color = chat_menu_text_color();
    skins::on(canvas).menu_panel(layout.card, &looks::menu());
    let item_look = looks::menu_item();
    let lit = hovered.or_else(|| form.location_list.map(|list| list.highlighted));
    let tick = seeddesk_ui::appearance::metric(18);
    for &(index, area) in &layout.rows {
        let Some(location) = form.locations.get(index) else {
            continue;
        };
        skins::on(canvas).menu_item(
            area,
            &item_look,
            State::REST
                .hovered(hovered == Some(index))
                .selected(lit == Some(index)),
        );
        let baseline = area.y + menu_baseline;
        if index == form.location {
            draw_text(
                canvas,
                font,
                area.x + CHAT_MENU_TEXT_LEFT,
                baseline,
                "✓",
                menu_size,
                menu_color,
            );
        }
        let kind = location.kind();
        let kind_width = text_width(font, kind, kind_size).ceil() as i32;
        let kind_left = area.x + area.width - CHAT_MENU_TEXT_LEFT - kind_width;
        draw_text(
            canvas,
            font,
            kind_left,
            baseline - 1,
            kind,
            kind_size,
            kind_color,
        );
        let label_left = area.x + CHAT_MENU_TEXT_LEFT + tick;
        draw_fitted_text(
            canvas,
            font,
            label_left,
            baseline,
            location.label(),
            (kind_left - label_left - 10).max(1),
            menu_size,
            menu_color,
        );
    }
}

/// The box the interactive-session row paints at its left, centered in the
/// row's height: the one part of the row that is drawn as a control, which
/// is what the hover lift lights while the pointer rests anywhere on the row.
pub(crate) fn new_app_interactive_box(row: Area) -> Area {
    let size = NEW_APP_INTERACTIVE_BOX.min(row.width).min(row.height);
    Area {
        x: row.x,
        y: row.y + (row.height - size).max(0) / 2,
        width: size,
        height: size,
    }
}

/// Draws the interactive-session checkbox and dynamic effect sentence; intentionally omits an
/// above-field label because the adjacent sentence itself reflects the toggled state.
pub(crate) fn render_new_app_interactive(
    canvas: &mut Canvas<'_>,
    font: &Font,
    card: Area,
    form: &NewAppForm,
    area: Area,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().dialogs;
    let typography = &theme.typography().dialogs;
    let field_size = theme.text(typography.new_app_field);
    let focused = form.focus == NewAppField::Interactive;
    let square = new_app_interactive_box(area);
    let (size, top) = (square.width, square.y);
    skins::on(canvas).check_box(
        square,
        &looks::dialogs::new_app_checkbox(form.interactive, focused),
        State::REST.selected(form.interactive).focused(focused),
    );
    if form.interactive {
        draw_centered_text(
            canvas,
            font,
            area.x + size / 2,
            top + size - 4,
            "✓",
            theme.text(typography.new_app_tick),
            theme.color(palette.new_app_tick),
        );
    }
    let baseline = area.y + area.height / 2 + 5;
    let right_edge = card.x + card.width - PICKER_PADDING;
    let label = panel_text("p0693");
    let label_left = area.x + size + 10;
    draw_fitted_text(
        canvas,
        font,
        label_left,
        baseline,
        label,
        (right_edge - label_left).max(1),
        field_size,
        theme.color(if focused {
            palette.new_app_interactive_focus
        } else {
            palette.new_app_interactive
        }),
    );
    let note_left = label_left + text_width(font, label, field_size).ceil() as i32 + 10;
    draw_fitted_text(
        canvas,
        font,
        note_left,
        baseline - 1,
        if form.interactive {
            panel_text("p0694")
        } else {
            panel_text("p0695")
        },
        (right_edge - note_left).max(1),
        theme.text(typography.new_app_interactive_note),
        theme.color(palette.new_app_interactive_note),
    );
}

/// One line of text in the title field, scrolled to the caret exactly as the
/// settings path field is.
#[allow(clippy::too_many_arguments)]
fn render_new_app_title(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &MutatorTheme,
    editor: &Editor,
    area: Area,
    text_left: i32,
    text_width_limit: i32,
    caret: bool,
) {
    crate::ui::paint::text_layout::paint_editor(
        canvas,
        font,
        editor,
        Area {
            x: text_left,
            y: area.y + NEW_APP_FIELD_PADDING,
            width: text_width_limit,
            height: theme.metric(theme.spacing().dialogs.new_app_line_height),
        },
        area.y + NEW_APP_FIELD_PADDING + 14,
        theme.text(theme.typography().dialogs.new_app_field),
        theme.color(theme.palette().field.text),
        caret,
    );
}

/// The description field's wrapped lines, showing the one the caret stands on
/// however long the description grows.
pub(crate) fn render_new_app_description(
    canvas: &mut Canvas<'_>,
    font: &Font,
    form: &NewAppForm,
    area: Area,
    text_width_limit: i32,
    caret: bool,
) {
    let theme = mutator_theme();
    let palette = theme.palette();
    let line_height = theme.metric(theme.spacing().dialogs.new_app_line_height);
    form.description_scale.set(canvas.scale);
    let geometry = form.description_layout(font, text_width_limit);
    let lines = &geometry.lines;
    let rows = new_app_description_rows(area.height);
    let first = wrapped_field_first_line(form.description_scroll, lines.len(), rows);
    let left = area.x + NEW_APP_TEXT_INSET;
    let top = area.y + NEW_APP_FIELD_PADDING;
    let style = crate::CachedFieldText {
        editor_id: std::ptr::from_ref(&form.description) as usize,
        size: theme.text(theme.typography().dialogs.new_app_field),
        line_height,
        baseline: 14,
        color: theme.color(palette.field.text),
    };
    let marks = looks::dialogs::field_marks();
    for (index, line) in lines.iter().enumerate().skip(first).take(rows) {
        let y = top + (index - first) as i32 * line_height;
        if let Some(selected) = form.description.selection() {
            if let Some(x) = geometry.selected_line_break(index, &selected) {
                skins::on(canvas).field_selection(
                    Area {
                        x: left + x.min(text_width_limit as f32).round() as i32,
                        y,
                        width: crate::line_break_mark_width(style.size),
                        height: line_height,
                    },
                    &marks,
                );
            }
            let selected = selected.start.max(line.start)..selected.end.min(line.end);
            if selected.start < selected.end {
                let x = geometry
                    .width(line, selected.start)
                    .min(text_width_limit as f32);
                let end = geometry
                    .width(line, selected.end)
                    .min(text_width_limit as f32);
                skins::on(canvas).field_selection(
                    Area {
                        x: left + x.round() as i32,
                        y,
                        width: (end - x).round() as i32,
                        height: line_height,
                    },
                    &marks,
                );
            }
        }
        crate::draw_cached_draft_line(
            canvas,
            font,
            left,
            left,
            left + text_width_limit,
            y,
            1,
            &geometry,
            form.description.text(),
            line,
            &[],
            &form.description_paint_pending,
            &form.description_paint_failed,
            style,
        );
    }
    if caret && !lines.is_empty() {
        let line = form.description_caret_line(lines);
        if first <= line && line < first + rows {
            let x = geometry
                .width(&lines[line], form.description.caret())
                .min(text_width_limit as f32);
            skins::on(canvas).field_caret(
                Area {
                    x: left + x.round() as i32,
                    y: top + (line - first) as i32 * line_height,
                    width: 2,
                    height: line_height,
                },
                &marks,
            );
        }
    }
    if geometry.loading || geometry.failed || form.description_paint_failed.get() {
        draw_text(
            canvas,
            font,
            left,
            area.y + area.height - 3,
            if geometry.failed || form.description_paint_failed.get() {
                panel_text("p0696")
            } else {
                panel_text("p0697")
            },
            10.0,
            theme.color(palette.dialogs.new_app_field_notice),
        );
    }
    draw_scrollbar(
        canvas,
        new_app_description_scrollbar(area, lines.len(), first),
    );
}
