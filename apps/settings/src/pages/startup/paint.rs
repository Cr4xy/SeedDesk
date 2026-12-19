use crate::pages::startup::{
    app::{App, Target},
    layout,
    widget::WidgetSource,
};
use crate::service_locale::text as locale_text;
use crate::theme;
use seeddesk_app_drawing::{
    canvas::{mix, Canvas},
    geom::Rect,
    text::{wrap, Align},
    widget_source,
};
use seeddesk_app_widgets::{
    choice::{self, RadioStyle},
    controls::{button, styled_check_box, wrapped_button, CheckBoxStyle, Look},
    reorder::Axis,
    scrollbar::Look as ScrollbarLook,
    split_pane::SplitStyle,
    status_line::{self, Line, StatusLine, Style, Words},
};
use seeddesk_ui::appearance::{metric, text_pixels, theme as ui_theme};

pub const DRAW: WidgetSource = widget_source!(Draw);

pub fn paragraph(canvas: &mut Canvas, app: &App, area: Rect, text: &str, color: u32) {
    let line = metric(19);
    for (index, words) in wrap(&app.text, text, area.width, text_pixels(13.0))
        .iter()
        .enumerate()
    {
        let y = area.y + line * index as i32;
        if y + line > area.bottom() {
            return;
        }
        app.text.draw_in(
            canvas,
            Rect::new(area.x, y, area.width, line),
            Align::Left,
            words,
            text_pixels(13.0),
            color,
        );
    }
}

pub fn frame(canvas: &mut Canvas, app: &App) {
    canvas.clear(theme::role_background());
    canvas.clipped(layout::detail_viewport(app), |canvas| {
        if app.selected_background.is_none() {
            if let Some(row) = app.view.rows.get(app.selected) {
                let area = |y, h| layout::detail_area(app, y, h);
                app.text.draw_in(canvas, area(80, 30), Align::Left, &row.name, text_pixels(18.0), theme::text());
                let status_color = ui_theme::with(|t| t.palette.settings.startup_status.argb());
                paragraph(canvas, app, area(114, 62), &row.status, status_color);
                paragraph(canvas, app, area(182, 76), &row.detail, theme::muted());
                for (y, line) in [(264, &row.path), (288, &row.command)] {
                    app.text.draw_in(canvas, area(y, 22), Align::Left, line, text_pixels(11.5), theme::muted());
                }
                if let (Some((note, trouble)), Some(note_area)) =
                    (app.choice_note(), layout::choice_note_area(app))
                {
                    let color = if trouble { theme::role_text_error() } else { theme::muted() };
                    paragraph(canvas, app, note_area, &note, color);
                }
                if app.confirm.is_some() {
                    paragraph(
                        canvas,
                        app,
                        area(536, 96),
                        locale_text("This can start another copy. It does not move windows from another desktop. Confirm only if that is what you want."),
                        theme::muted(),
                    );
                }
            } else {
                let empty = if app.view.busy {
                    "Inspecting startup entries…"
                } else {
                    "No startup entries are listed. Rescan after installing an application startup entry."
                };
                paragraph(canvas, app, layout::detail_area(app, 90, 120), locale_text(empty), theme::muted());
            }
        }
        for word in layout::background_detail(app).words {
            app.text.draw_in(canvas, word.area, Align::Left, &word.text, text_pixels(13.0), theme::text());
        }
    });

    let palette = theme::buttons();
    let plain_button = theme::button(Look::Plain, text_pixels(13.0));
    let selected_row = app.selected_row_target();
    let selected_fill = ui_theme::with(|t| t.palette.settings.page_startup_frame.argb());
    for c in layout::controls(app) {
        if c.target == Target::RetryOrderSave {
            continue;
        }
        if let Target::Scrollbar(pane) = c.target {
            if let Some(bar) = layout::scrollbar(app, pane) {
                let look = ScrollbarLook::standard();
                let look = if app.enabled(c.target) {
                    look
                } else {
                    ScrollbarLook {
                        thumb: mix(look.track.unwrap_or(look.thumb), look.thumb, 0.5),
                        ..look
                    }
                };
                bar.paint(canvas, look);
            }
            continue;
        }
        let state = app.button_state(c.target);
        canvas.clipped(c.visible, |canvas| match c.target {
            Target::Row(_) | Target::PermissionRow(_) => {
                let _control = seeddesk_app_drawing::shown_text::control();
                let fill = if c.target == selected_row && app.armed {
                    selected_fill
                } else {
                    palette.face(state)
                };
                canvas.fill(c.area, fill);
                let label = app
                    .text
                    .ellipsize(&c.label, text_pixels(13.0), c.area.width - 16);
                let ink = if app.enabled(c.target) {
                    theme::text()
                } else {
                    theme::muted()
                };
                app.text.draw_in(
                    canvas,
                    Rect::new(c.area.x + 8, c.area.y, c.area.width - 16, c.area.height),
                    Align::Left,
                    &label,
                    text_pixels(13.0),
                    ink,
                );
            }
            target if target.is_mode() => {
                // Entry startup mode is one shared radio group; while unchangeable (awaiting a
                // reply or lacking a saveable identity), every option is drawn switched off.
                choice::radio(
                    canvas,
                    &app.text,
                    c.area,
                    &c.label,
                    app.chosen(target),
                    state,
                    &RadioStyle::standard(),
                );
            }
            Target::DesktopTool => {
                styled_check_box(
                    canvas,
                    &app.text,
                    c.area,
                    &c.label,
                    app.desktop_tool(),
                    state,
                    &CheckBoxStyle::standard(),
                );
            }
            Target::Background(_) => {
                wrapped_button(
                    canvas,
                    &app.text,
                    c.area,
                    &c.label,
                    &layout::background_button_style(c.look),
                    state,
                    layout::wrapped_label(),
                );
            }
            _ => button(canvas, &app.text, c.area, &c.label, &plain_button, state),
        });
    }
    app.reorder.paint(
        canvas,
        Axis::Vertical,
        layout::list_viewport(app),
        &layout::reorder_rows(app),
    );
    layout::split(app).paint(canvas, app.list_split.look(), &SplitStyle::standard());
    status(app, layout::status_bar(app)).paint(canvas, &app.text);
    button(
        canvas,
        &app.text,
        layout::retry_area(app),
        locale_text("Retry"),
        &plain_button,
        app.button_state(Target::RetryOrderSave),
    );
}

#[must_use]
pub fn status(app: &App, area: Rect) -> StatusLine {
    let mut words = Vec::new();
    if let Some(order) = app.order_failure_words() {
        words.push(order);
    }
    for source in [&app.message, app.background_status()] {
        if !source.text().is_empty() {
            words.push(source.or_else(Words::default));
        }
    }
    let line = if words.is_empty() {
        Line::new(Words::default())
    } else {
        Line::panes(words)
    };
    status_line::lay_out(&app.text, area, line.keep(metric(92)), &Style::document())
}
