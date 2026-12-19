//! Painter owns visual styling only and draws strictly into `layout`-computed boxes without
//! re-measuring.
//! Secrets render as one bullet per character unless `App::revealed` is set; all other fields
//! render unmasked.

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::looks;
use seeddesk_app_drawing::text::{Align, Text};
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::controls::{button, Look};
use seeddesk_app_widgets::status_line::{self, Line, StatusLine, Style};
use seeddesk_ui::appearance::skin;
use seeddesk_ui::ButtonState;

use crate::pages::keyrings::app::{self, Action, App, Focus, Row, Target};
use crate::pages::keyrings::dialog::Dialog;
use crate::pages::keyrings::layout::{
    self, DetailLayout, DialogLayout, FieldBox, Layout, SidebarLayout,
};
use crate::pages::keyrings::model::Keyring;
use crate::pages::keyrings::theme;
use crate::pages::keyrings::widget::WidgetSource;
use crate::service_locale as loc;

/// Header strip title; must match the catalog title.
pub const TITLE: &str = "Your keyrings";
pub const PAGE: &str = "Keyrings page";

pub const WINDOW_DRAW: WidgetSource = widget_source!(Draw);
pub const HEADER_DRAW: WidgetSource = widget_source!(Draw);
pub const SIDEBAR_DRAW: WidgetSource = widget_source!(Draw);
pub const DETAIL_DRAW: WidgetSource = widget_source!(Draw);
pub const SECRET_DRAW: WidgetSource = widget_source!(Draw);
pub const BUTTON_DRAW: WidgetSource = widget_source!(Draw);
pub const DIALOG_DRAW: WidgetSource = widget_source!(Draw);

pub fn frame(canvas: &mut Canvas, app: &App) {
    let layout = layout::compute(app);
    draw(canvas, app, &layout);
}

struct Painter<'a, 'b> {
    canvas: &'a mut Canvas<'b>,
    app: &'a App,
}

impl Painter<'_, '_> {
    fn panel(&mut self, area: Rect, fill: u32) {
        let panel = looks::widget()
            .rest(looks::colour(fill))
            .edge(1, looks::colour(theme::role_card_edge()))
            .corners(looks::rounded(theme::role_card_radius()));
        looks::paint(self.canvas, 1.0, |canvas, theme| {
            skin::card(canvas, theme, looks::area(area), &panel, skin::State::REST);
        });
    }

    fn button(&mut self, area: Rect, label: &str, look: Look, size: f32, target: Target) {
        button(
            self.canvas,
            &self.app.text,
            area,
            label,
            &crate::theme::button(look, size).focused(self.app.focused_target() == Some(target)),
            state(self.app, target),
        );
    }

    fn small_button(&mut self, area: Rect, label: &str, look: Look, target: Target) {
        self.button(area, label, look, theme::small_size(), target);
    }

    fn text(&mut self, area: Rect, text: &str, size: f32, colour: u32) {
        self.app
            .text
            .draw_in(self.canvas, area, Align::Left, text, size, colour);
    }

    fn small(&mut self, area: Rect, text: &str, colour: u32) {
        self.text(area, text, theme::small_size(), colour);
    }
}

pub fn draw(canvas: &mut Canvas, app: &App, layout: &Layout) {
    canvas.clear(theme::role_background());
    header(canvas, app, layout);
    sidebar(canvas, app, &layout.sidebar);
    detail(canvas, app, &layout.detail);
    layout
        .split
        .paint(canvas, app.column_split.look(), &layout::divider_style());
    status(app, layout.status).paint(canvas, &app.text);
    Painter { canvas, app }.small_button(
        layout::retry_area(layout.status),
        loc::text("Retry"),
        Look::Plain,
        Target::RetrySave,
    );
    if let (Some(dialog), Some(placed)) = (app.dialog.as_ref(), layout.dialog.as_ref()) {
        self::dialog(canvas, app, dialog, placed);
    }
}

fn header(canvas: &mut Canvas, app: &App, layout: &Layout) {
    canvas.fill(layout.header, theme::role_header());
    canvas.fill(
        Rect::new(
            layout.header.x,
            layout.header.bottom() - 1,
            layout.header.width,
            1,
        ),
        theme::role_divider(),
    );
    let (mark, rest) = layout.title.split_left(theme::header_height() / 2);
    canvas.padlock(
        Rect::centred_in(mark, mark.width, mark.width).intersect(layout.title),
        theme::accent(),
    );
    app.text.heading().draw_in(
        canvas,
        rest.split_left(theme::role_gap()).1,
        Align::Left,
        loc::text(TITLE),
        theme::title_size(),
        theme::role_text_strong(),
    );
}

#[must_use]
pub fn status(app: &App, area: Rect) -> StatusLine {
    status_line::lay_out(
        &app.text,
        area,
        Line::new(app.status_line()).keep(theme::save_width()),
        &Style::document(),
    )
}

fn sidebar(canvas: &mut Canvas, app: &App, sidebar: &SidebarLayout) {
    let mut p = Painter { canvas, app };
    p.panel(sidebar.area, theme::role_sidebar());
    p.text(
        sidebar.heading,
        loc::text(app::KEYRINGS_HEADING),
        theme::text_size(),
        theme::role_text_strong(),
    );
    for &(action, area) in &sidebar.buttons {
        p.small_button(
            area,
            action.label(),
            look_of(action),
            Target::Action(action),
        );
    }

    if sidebar.rows.is_empty() {
        let note = if app.no_service {
            &loc::render(&crate::pages::keyrings::secrets::Failure::NoService.owned_message())
        } else {
            loc::text(app::EMPTY_KEYRING_LINE)
        };
        paragraph(canvas, &app.text, sidebar.note, note);
        return;
    }

    canvas.clipped(sidebar.rows_area, |canvas| {
        for row in &sidebar.rows {
            self::row(canvas, app, row);
        }
    });

    sidebar
        .bar
        .paint(canvas, seeddesk_app_widgets::scrollbar::Look::standard());
}

fn row(canvas: &mut Canvas, app: &App, row: &layout::RowLayout) {
    let target = Target::Row(row.row);
    let mut p = Painter { canvas, app };
    if !app.enabled(target) {
        let label = match row.row {
            Row::Keyring(at) => app.contents.keyring(at).map(Keyring::shown_label),
            Row::Item(at) => app
                .keyring()
                .and_then(|keyring| keyring.items.get(at))
                .map(|item| item.shown_label()),
        }
        .unwrap_or("");
        let shown = loc::deferred_with_raw_fallback(
            "{label} · Unavailable",
            "label",
            label,
            "Unavailable:",
        );
        p.small(row.label, &shown, theme::TEXT_MUTED);
        return;
    }
    let _control = seeddesk_app_drawing::shown_text::control();
    let chosen = app.selected_row() == Some(row.row);
    let pointed = state(app, target);
    let lit = looks::widget()
        .selected(looks::colour(theme::row_selected()))
        .hover(looks::colour(theme::role_row_hovered()));
    looks::paint(p.canvas, 1.0, |canvas, theme| {
        skin::card(
            canvas,
            theme,
            looks::area(row.area),
            &lit,
            skin::State::REST
                .selected(chosen)
                .hovered(matches!(
                    pointed,
                    ButtonState::Hovered | ButtonState::Pressed
                ))
                .pressed(pointed == ButtonState::Pressed),
        );
    });
    match row.row {
        Row::Keyring(at) => {
            let Some(keyring) = app.contents.keyring(at) else {
                return;
            };
            p.canvas.fill(
                Rect::new(row.area.x, row.area.y, row.area.width, 1),
                theme::role_row_edge(),
            );
            p.text(
                row.label,
                keyring.shown_label(),
                theme::text_size(),
                theme::role_text(),
            );
            let default = app.contents.is_default(&keyring.path);
            let colour = if keyring.locked {
                theme::accent()
            } else {
                theme::role_text_muted()
            };
            p.small(row.state, &keyring.state_line(default), colour);
            mark(p.canvas, row.mark, keyring, default);
        }
        Row::Item(at) => {
            let Some(item) = app.contents.item(app.keyring_index().unwrap_or(0), at) else {
                return;
            };
            let colour = if chosen {
                theme::role_text_strong()
            } else {
                theme::role_text()
            };
            p.small(row.label, item.shown_label(), colour);
        }
    }
}

fn mark(canvas: &mut Canvas, area: Rect, keyring: &Keyring, default: bool) {
    if keyring.locked {
        canvas.padlock(area, theme::accent());
        return;
    }
    if default {
        let dot = Rect::centred_in(area, area.width / 2, area.width / 2);
        canvas.fill_rounded(dot, dot.width / 2, theme::role_default_mark());
    }
}

fn detail(canvas: &mut Canvas, app: &App, detail: &DetailLayout) {
    let mut p = Painter { canvas, app };
    for &(action, area) in &detail.buttons {
        p.small_button(
            area,
            action.label(),
            look_of(action),
            Target::Action(action),
        );
    }
    p.panel(detail.card, theme::role_card());
    if let Some(note) = app.detail_note() {
        paragraph(p.canvas, &app.text, detail.note, note);
        return;
    }

    p.small(
        detail.name_label,
        loc::text(app::NAME_LABEL),
        theme::role_text_muted(),
    );
    box_with_text(p.canvas, app, detail.name, Target::Label);
    if let Some(note) = app.metadata_note(Target::Label) {
        p.small(detail.name.note, note, theme::role_text_error());
    }
    p.small(
        detail.attributes_heading,
        loc::text(app::ATTRIBUTES_HEADING),
        theme::role_text_muted(),
    );
    p.canvas.clipped(detail.attributes_area, |canvas| {
        let mut p = Painter { canvas, app };
        for row in &detail.attributes {
            for (field, target) in [
                (row.key, Target::AttributeKey(row.at)),
                (row.value, Target::AttributeValue(row.at)),
            ] {
                box_with_text(p.canvas, app, field, target);
                if app.metadata_note(target).is_some() {
                    p.small(
                        field.note,
                        loc::text("Shown partly; edit replaces it"),
                        theme::role_text_error(),
                    );
                }
            }
            let removing = state(app, Target::RemoveAttribute(row.at));
            let colour = if matches!(removing, ButtonState::Hovered | ButtonState::Pressed) {
                theme::role_text_error()
            } else {
                theme::role_text_muted()
            };
            app.text.draw_in(
                p.canvas,
                row.remove,
                Align::Centre,
                app::REMOVE_MARK,
                theme::text_size(),
                colour,
            );
        }
    });
    detail.attributes_bar.paint(
        p.canvas,
        app.form.scroll.look(
            seeddesk_app_widgets::scrollbar::Look::standard(),
            app.pointer
                .is_some_and(|(x, y)| detail.attributes_bar.thumb.holds(x, y)),
        ),
    );
    p.small_button(
        detail.add_attribute,
        loc::text(app::ADD_ATTRIBUTE_LABEL),
        Look::Plain,
        Target::AddAttribute,
    );

    for (label, row, unix) in [
        (
            app::CREATED_LABEL,
            detail.created,
            app.item().map_or(0, |item| item.created),
        ),
        (
            app::MODIFIED_LABEL,
            detail.modified,
            app.item().map_or(0, |item| item.modified),
        ),
    ] {
        p.small(row.label, loc::text(label), theme::role_text_muted());
        p.small(row.value, &app.moment(unix), theme::role_text());
    }

    secret(p.canvas, app, detail);
    p.button(
        detail.save,
        app.save_label(),
        Look::Primary,
        theme::text_size(),
        Target::Save,
    );
}

fn secret(canvas: &mut Canvas, app: &App, detail: &DetailLayout) {
    let mut p = Painter { canvas, app };
    p.small(
        detail.secret_label,
        loc::text(app::SECRET_LABEL),
        theme::role_text_muted(),
    );
    let _unrecorded = seeddesk_app_drawing::shown_text::unrecorded();
    let focused = app.focus == Focus::Secret;
    let style = theme::field();
    // A secret nobody has unlocked yet says so in its box instead of
    // showing an empty line, whatever has the keys.
    seeddesk_app_widgets::controls::field_frame(
        p.canvas,
        detail.secret.area,
        &style,
        focused,
        false,
        1.0,
    );
    if app.form.secret_known {
        style.paint_line(
            p.canvas,
            &app.text,
            detail.secret.text,
            &app.form.secret,
            focused,
        );
    } else {
        p.text(
            detail.secret.text,
            loc::text(app::SECRET_HIDDEN_HINT),
            style.size,
            style.hint,
        );
    }
    let reveal_label = loc::text(if app.form.revealed {
        app::HIDE_LABEL
    } else {
        app::REVEAL_LABEL
    });
    p.small_button(detail.reveal, reveal_label, Look::Plain, Target::Reveal);
}

fn box_with_text(canvas: &mut Canvas, app: &App, field_box: FieldBox, target: Target) {
    let focused = app.focused_target() == Some(target);
    match app.field(target) {
        Some(field) => seeddesk_app_widgets::controls::styled_field_box(
            canvas,
            &app.text,
            field_box.area,
            field_box.text,
            field,
            focused,
            "",
            &theme::field(),
        ),
        None => seeddesk_app_widgets::controls::field_frame(
            canvas,
            field_box.area,
            &theme::field(),
            focused,
            false,
            1.0,
        ),
    }
}

fn dialog(canvas: &mut Canvas, app: &App, dialog: &Dialog, placed: &DialogLayout) {
    let title = dialog.title();
    let answers = layout::dialog_answers(dialog);
    seeddesk_app_widgets::dialog::paint(
        canvas,
        &app.text,
        &placed.frame,
        &layout::dialog_spec(app, dialog, &title, &answers),
        &seeddesk_app_widgets::dialog::DialogStyle::standard(),
        |index| {
            state(
                app,
                if index == 0 {
                    Target::DialogConfirm
                } else {
                    Target::DialogCancel
                },
            )
        },
    );
}

#[must_use]
pub fn state(app: &App, target: Target) -> ButtonState {
    app.pressing
        .state(&target, app.hovered.as_ref(), app.enabled(target))
}

#[must_use]
pub const fn look_of(action: Action) -> Look {
    if action.destroys() {
        Look::Danger
    } else {
        Look::Plain
    }
}

/// Wraps prose across lines instead of using `draw_in`, which truncates with an ellipsis unsuitable
/// for readable notes and dialogs.
fn paragraph(canvas: &mut Canvas, text: &Text, area: Rect, sentence: &str) {
    let line_height = text.line_height(theme::small_size());
    let mut top = area.y;
    for line in seeddesk_app_drawing::text::wrap(text, sentence, area.width, theme::small_size()) {
        if top + line_height > area.bottom() {
            return;
        }
        text.draw_in(
            canvas,
            Rect::new(area.x, top, area.width, line_height),
            Align::Left,
            &line,
            theme::small_size(),
            theme::role_text_muted(),
        );
        top += line_height;
    }
}

#[cfg(test)]
mod tests {
    use super::{draw, frame, TITLE};
    use crate::pages::keyrings::app::{self, Action, Target};
    use crate::pages::keyrings::dialog::Kind;
    use crate::pages::keyrings::fixture::{app, filled_item, paint_frame, type_into};
    use crate::pages::keyrings::keyring::Update;
    use crate::pages::keyrings::layout;
    use crate::pages::keyrings::model::{UNNAMED_ITEM, UNNAMED_KEYRING};
    use crate::pages::keyrings::theme;
    use seeddesk_app_drawing::canvas::Canvas;
    use seeddesk_app_drawing::geom::Rect;
    use seeddesk_app_widgets::status_line::Style;
    use seeddesk_settings_ui::test_support::Frame;

    #[test]
    fn every_size_the_window_can_be_draws_inside_itself() {
        let mut app = filled_item(0);
        for (width, height) in [
            (
                i32::try_from(theme::MINIMUM_WIDTH).unwrap(),
                i32::try_from(theme::MINIMUM_HEIGHT).unwrap(),
            ),
            (theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT),
            (1600, 1100),
            (theme::INITIAL_WIDTH, 320),
            (400, 300),
        ] {
            app.resized(width, height);
            for scale in [1, 2] {
                let _ = paint_frame(&app, scale);
            }
        }
        app.open_dialog(Kind::DeleteKeyring {
            collection: "/c/login".to_owned(),
            label: "Login".to_owned(),
        });
        app.resized(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
        let _ = paint_frame(&app, 1);
        app.resized(400, 300);
        let _ = paint_frame(&app, 1);
    }

    #[test]
    fn what_is_on_the_window_is_really_drawn_there() {
        let app = filled_item(0);
        let layout = layout::compute(&app);
        let painted = paint_frame(&app, 1);
        for area in [
            layout.header,
            layout.sidebar.area,
            layout.detail.card,
            layout.detail.name.area,
            layout.detail.secret.area,
        ] {
            assert!(
                painted.anything_in(area, theme::role_background()),
                "{area:?} was not drawn"
            );
        }
        assert_eq!(
            Some(painted.pixel(layout.status.x + 1, layout.status.bottom() - 1)),
            Style::document().ground,
            "the line along the bottom stands on the ground a page stands on"
        );
    }

    #[test]
    fn the_secret_is_bullets_until_somebody_asks_for_it() {
        let mut app = filled_item(0);
        let layout = layout::compute(&app);
        app.reveal();
        app.commands.clear();
        app.apply(Update::Secret {
            id: 1,
            item: "/c/login/1".to_owned(),
            result: Ok("correct horse".to_owned()),
        });
        assert!(app.form.revealed);
        let revealed = paint_frame(&app, 1);

        app.activate(Target::Reveal);
        assert!(!app.form.revealed);
        let hidden = paint_frame(&app, 1);
        assert_ne!(
            revealed.bytes, hidden.bytes,
            "the hidden and the shown secret drew the same pixels"
        );
        assert!(hidden.anything_in(layout.detail.secret.text, theme::field().face));
        assert_eq!(app.form.secret.display().chars().count(), 13);
        assert!(app
            .form
            .secret
            .display()
            .chars()
            .all(|mark| mark == '\u{2022}'));
    }

    /// Every word this window can put on the screen is one the compiled-in
    /// font really has, so no label can quietly become an empty box.
    #[test]
    fn every_word_this_window_says_is_in_the_font() {
        let app = app();
        let mut words: Vec<String> = vec![
            TITLE.to_owned(),
            app::RESTING_LINE.to_owned(),
            app::NOTHING_PICKED_LINE.to_owned(),
            app::LOCKED_KEYRING_LINE.to_owned(),
            app::EMPTY_KEYRING_LINE.to_owned(),
            app::SECRET_HIDDEN_HINT.to_owned(),
            app::ATTRIBUTES_HEADING.to_owned(),
            app::ADD_ATTRIBUTE_LABEL.to_owned(),
            app::REMOVE_MARK.to_owned(),
            app::REVEAL_LABEL.to_owned(),
            app::HIDE_LABEL.to_owned(),
            app::SAVE_LABEL.to_owned(),
            app::NAME_LABEL.to_owned(),
            app::CREATED_LABEL.to_owned(),
            app::MODIFIED_LABEL.to_owned(),
            app::SECRET_LABEL.to_owned(),
            app::KEYRINGS_HEADING.to_owned(),
            app::NO_TIME.to_owned(),
            UNNAMED_ITEM.to_owned(),
            UNNAMED_KEYRING.to_owned(),
            crate::pages::keyrings::secrets::NO_SERVICE_LINE.to_owned(),
            crate::pages::keyrings::secrets::UNSUPPORTED_LINE.to_owned(),
            crate::pages::keyrings::dialog::CANCEL_BUTTON.to_owned(),
            seeddesk_app_drawing::text::masked("0123456789abcdef"),
            // The one keyring row that carries a mark rather than a letter.
            crate::pages::keyrings::model::Keyring::default().state_line(true),
        ];
        words.extend(
            Action::ALL
                .into_iter()
                .flat_map(|action| [action.label().to_owned(), action.description().to_owned()]),
        );
        for kind in [
            Kind::DeleteKeyring {
                collection: "/c".to_owned(),
                label: "K".to_owned(),
            },
            Kind::DeleteItem {
                item: "/c/1".to_owned(),
                label: "I".to_owned(),
            },
        ] {
            let dialog = crate::pages::keyrings::dialog::Dialog::new(kind);
            words.push(dialog.title());
            words.push(dialog.note().to_owned());
            words.push(dialog.confirm_label().to_owned());
        }
        for word in words {
            assert!(
                app.text.measure(&word, theme::text_size()) > 0,
                "the font cannot draw {word:?}"
            );
        }
    }

    #[test]
    fn a_dialog_dims_the_window_behind_it() {
        let mut app = filled_item(0);
        let behind = paint_frame(&app, 1);
        let layout = layout::compute(&app);
        let sidebar = layout.sidebar.rows[0].area;

        app.open_dialog(Kind::DeleteKeyring {
            collection: "/c/login".to_owned(),
            label: "Login".to_owned(),
        });
        let over = paint_frame(&app, 1);
        let (x, y) = (sidebar.x + 4, sidebar.y + 4);
        assert_ne!(
            behind.pixel(x, y),
            over.pixel(x, y),
            "the window behind the dialog was not dimmed"
        );
        let card = layout::compute(&app)
            .dialog
            .expect("the dialog is laid out")
            .card;
        assert!(over.anything_in(card, theme::role_background()));
    }

    #[test]
    fn the_box_with_the_keys_draws_a_caret() {
        let mut app = filled_item(0);
        let now = std::time::Instant::now();
        type_into(&mut app, Target::Label, "!");
        let layout = layout::compute(&app);
        let width = app.width;
        let mut bytes = vec![0_u8; (width * app.height * 4) as usize];
        frame(
            &mut Canvas::new(&mut bytes, width, app.height, 1).at_time(now),
            &app,
        );
        let painted = Frame {
            bytes,
            width,
            height: app.height,
            scale: 1,
        };
        let caret = Rect::new(
            layout.detail.name.text.x + app.text.measure("Mail!", theme::text_size()),
            layout.detail.name.text.y + 4,
            1,
            layout.detail.name.text.height - 8,
        );
        assert!(
            painted.anything_in(caret, theme::field().face),
            "the box with the keys draws its caret"
        );
    }

    #[test]
    fn painting_into_a_given_layout_is_painting_the_same_window() {
        let app = filled_item(1);
        let direct = paint_frame(&app, 1);
        let indirect = Frame::render(app.width, app.height, 1, |canvas| {
            draw(canvas, &app, &layout::compute(&app));
        });
        assert_eq!(direct.bytes, indirect.bytes);
    }
}
