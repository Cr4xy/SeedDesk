//! Paints keyboard views strictly inside rects computed by layout without re-measuring text or
//! geometry.

use crate::localization::text as t;
use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::icon::{self, Common};
use seeddesk_app_drawing::looks;
use seeddesk_app_drawing::text::{Align, Text};
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::choice;
use seeddesk_app_widgets::controls::{button, ButtonEdge, ButtonStyle, Look};
use seeddesk_app_widgets::scrollbar::Look as ScrollbarLook;
use seeddesk_app_widgets::status_line::{self, Line, StatusLine, Style, Words};
use seeddesk_ui::appearance::skin;
use seeddesk_ui::ButtonState;

use crate::keyboard::app::{App, Target};
use crate::keyboard::geom::Rect;
use crate::keyboard::layout::{self, CatalogueLayout, InUseLayout, InUseRow, Layout};
use crate::keyboard::theme;
use crate::keyboard::widget::WidgetSource;

pub const WINDOW_DRAW: WidgetSource = widget_source!(Draw);
pub const TYPING_DRAW: WidgetSource = widget_source!(Draw);
pub const IN_USE_DRAW: WidgetSource = widget_source!(Draw);
pub const MEMORY_DRAW: WidgetSource = widget_source!(Draw);
pub const CATALOGUE_DRAW: WidgetSource = widget_source!(Draw);
pub const SEARCH_DRAW: WidgetSource = widget_source!(Draw);
pub const BUTTON_DRAW: WidgetSource = widget_source!(Draw);
pub const HEADING_DRAW: WidgetSource = widget_source!(Draw);
pub const SCROLLBAR_DRAW: WidgetSource = widget_source!(Draw);

pub(super) struct Brush<'a, 'b> {
    pub canvas: &'a mut Canvas<'b>,
    pub text: &'a Text,
}

impl<'a, 'b> Brush<'a, 'b> {
    pub(super) fn new(canvas: &'a mut Canvas<'b>, text: &'a Text) -> Self {
        Self { canvas, text }
    }

    pub(super) fn draw(&mut self, area: Rect, align: Align, content: &str, size: f32, colour: u32) {
        self.text
            .draw_in(self.canvas, area, align, content, size, colour);
    }

    pub(super) fn text(&mut self, area: Rect, content: &str, colour: u32) {
        self.draw(area, Align::Left, content, theme::text_size(), colour);
    }

    pub(super) fn small(&mut self, area: Rect, align: Align, content: &str, colour: u32) {
        self.draw(area, align, content, theme::small_size(), colour);
    }

    pub(super) fn muted(&mut self, area: Rect, content: &str) {
        self.small(area, Align::Left, content, theme::role_text_muted());
    }

    /// `content` broken into as many lines of `line` pixels as `area` holds.
    /// What does not fit is shortened on the last of them; the drawing
    /// itself shortens it, so a copy still takes all of it.
    pub(super) fn wrapped(&mut self, area: Rect, line: i32, content: &str, size: f32, colour: u32) {
        let room = usize::try_from(area.height / line.max(1))
            .unwrap_or(0)
            .max(1);
        let rows = seeddesk_app_drawing::text::wrap(self.text, content, area.width, size);
        let mut shown = 0;
        for (index, row) in rows.iter().take(room).enumerate() {
            let start = content[shown..].find(row.as_str()).unwrap_or(0) + shown;
            let rest;
            let words = if index + 1 == room && rows.len() > room {
                rest = content[start..].replace(['\n', '\r'], " ");
                rest.as_str()
            } else {
                row
            };
            let place = Rect::new(area.x, area.y + index as i32 * line, area.width, line);
            self.draw(place, Align::Left, words, size, colour);
            shown = start + row.len();
        }
    }

    pub(super) fn button(
        &mut self,
        area: Rect,
        label: &str,
        look: Look,
        size: f32,
        state: ButtonState,
    ) {
        button(
            self.canvas,
            self.text,
            area,
            label,
            &crate::theme::button(look, size),
            state,
        );
    }

    pub(super) fn plain_button(&mut self, area: Rect, label: &str, state: ButtonState) {
        self.button(area, label, Look::Plain, theme::text_size(), state);
    }

    pub(super) fn field(
        &mut self,
        area: Rect,
        text_area: Rect,
        field: &seeddesk_app_widgets::field::Field,
        focused: bool,
        hint: &str,
    ) {
        seeddesk_app_widgets::controls::styled_field_box(
            self.canvas,
            self.text,
            area,
            text_area,
            field,
            focused,
            hint,
            &theme::field(),
        );
    }

    pub(super) fn panel(&mut self, area: Rect) {
        let panel = looks::widget()
            .rest(looks::colour(theme::role_panel()))
            .edge(1, looks::colour(theme::role_panel_edge()))
            .corners(looks::rounded(theme::role_radius()));
        looks::paint(self.canvas, 1.0, |canvas, theme| {
            skin::card(canvas, theme, looks::area(area), &panel, skin::State::REST);
        });
    }

    pub(super) fn list_row(&mut self, area: Rect, state: ButtonState, selected: bool) {
        let face = match state {
            ButtonState::Idle if selected => theme::row_selected(),
            ButtonState::Hovered => theme::role_row_hovered(),
            ButtonState::Pressed => theme::button_pressed(),
            ButtonState::Idle | ButtonState::Disabled => theme::role_row(),
        };
        let lit = looks::widget().rest(looks::colour(face));
        looks::paint(self.canvas, 1.0, |canvas, theme| {
            skin::card(
                canvas,
                theme,
                looks::area(area),
                &lit,
                looks::state(state).selected(selected),
            );
        });
        self.canvas.fill(
            Rect::new(area.x, area.bottom() - 1, area.width, 1),
            theme::role_row_edge(),
        );
    }

    pub(super) fn clipped(&mut self, area: Rect, draw: impl FnOnce(&mut Brush<'_, '_>)) {
        let text = self.text;
        self.canvas
            .clipped(area, |canvas| draw(&mut Brush { canvas, text }));
    }
}

pub fn frame(canvas: &mut Canvas, app: &App) {
    let layout = layout::compute(app);
    draw(canvas, app, &layout);
}

pub fn draw(canvas: &mut Canvas, app: &App, layout: &Layout) {
    canvas.clear(theme::role_background());
    if app.shortcuts.open {
        crate::keyboard::shortcuts::draw(canvas, app);
        if let Some(editor) = &app.shortcuts.editor {
            crate::keyboard::command_editor::draw(canvas, app, editor);
        }
        return;
    }
    let mut b = Brush::new(canvas, &app.text);
    header(&mut b, app, layout);
    if app.characters.is_open() {
        crate::keyboard::character_view::draw(b.canvas, app);
        status(app, layout.status).paint(b.canvas, &app.text);
        return;
    }
    in_use(&mut b, app, &layout.in_use);
    catalogue(&mut b, app, &layout.catalogue);
    layout
        .split
        .paint(b.canvas, app.in_use_split.look(), &layout::divider_style());
    status(app, layout.status).paint(b.canvas, &app.text);
}

fn header(b: &mut Brush<'_, '_>, app: &App, layout: &Layout) {
    b.canvas.fill(layout.header, theme::role_header());
    b.canvas.fill(
        Rect::new(
            layout.header.x,
            layout.header.bottom() - 1,
            layout.header.width,
            1,
        ),
        theme::role_divider(),
    );
    b.muted(layout.typing_heading, t("Typing now"));
    let count_width = if app.live.groups.len() > 1 {
        (layout.typing_name.width / 3).min(seeddesk_ui::appearance::metric(360))
    } else {
        0
    };
    let (name, count) = layout.typing_name.split_right(count_width);
    b.draw(
        name,
        Align::Left,
        app.typing_now()
            .unwrap_or(t("no keyboard has said what it types")),
        theme::title_size(),
        theme::accent(),
    );
    if app.live.groups.len() > 1 {
        let switch = app.switch_name();
        let said = if switch.is_empty() || app.switch().is_empty() {
            crate::localization::plural(
                "layouts-in-use",
                app.live.groups.len() as u64,
                &[("count", &app.live.groups.len().to_string())],
            )
        } else {
            crate::localization::message_with_detail(
                "layout-switches",
                &[("shortcut", switch)],
                "layout-switches-heading",
                switch,
            )
        };
        b.small(count, Align::Right, &said, theme::role_text_muted());
    }
}

#[must_use]
pub fn status(app: &App, area: Rect) -> StatusLine {
    status_line::lay_out(
        &app.text,
        area,
        Line::new(app.message.or_else(Words::default)),
        &Style::document(),
    )
}

fn in_use(b: &mut Brush<'_, '_>, app: &App, layout: &InUseLayout) {
    b.muted(layout.heading, t("In use"));
    b.clipped(layout.viewport, |b| in_use_content(b, app, layout));
    layout.bar.paint(
        b.canvas,
        app.in_use_scroll.look(
            ScrollbarLook::standard(),
            app.hover == Some(Target::InUseScrollbar),
        ),
    );
}

fn in_use_content(b: &mut Brush<'_, '_>, app: &App, layout: &InUseLayout) {
    if layout.rows.is_empty() {
        b.text(
            layout.note,
            t("This desktop has not said what it types on."),
            theme::role_text_muted(),
        );
    }
    for row in &layout.rows {
        self::row(b, app, row);
    }
    layout_memory(b, app, layout);
    b.muted(layout.switch_heading, t("Switch with"));
    b.plain_button(
        layout.switch,
        app.switch_name(),
        app.button_state(Target::Switch, true),
    );
    b.muted(layout.compose_heading, t("Compose key"));
    b.plain_button(
        layout.compose,
        app.compose_name(),
        app.button_state(Target::Compose, true),
    );
    b.plain_button(
        layout.reset,
        t("Use the desktop's own keyboard"),
        app.button_state(Target::Reset, app.chosen),
    );
    b.muted(layout.input_method_heading, t("Input method"));
    let (label, enabled) = app.input_method_button();
    b.plain_button(
        layout.input_method,
        &label,
        app.button_state(Target::InputMethod, enabled),
    );
}

fn layout_memory(b: &mut Brush<'_, '_>, app: &App, layout: &InUseLayout) {
    b.muted(layout.memory_heading, t("When you switch windows"));
    let style = theme::radio();
    for (answer, (mode, words)) in layout.memory.iter().zip(layout::MEMORY_MODES) {
        let _control = b.canvas.control_area(answer.row);
        let state = app.button_state(Target::LayoutMemory(mode), true);
        choice::radio_mark(
            b.canvas,
            answer.ring,
            app.selected_layout_memory_mode() == Some(mode),
            state,
            &style,
        );
        let ink = if state == ButtonState::Disabled {
            style.label_disabled
        } else {
            style.label
        };
        b.wrapped(
            answer.label,
            theme::radio_line(),
            t(words),
            style.label_size,
            ink,
        );
    }
}

fn row(b: &mut Brush<'_, '_>, app: &App, row: &InUseRow) {
    let _control = seeddesk_app_drawing::shown_text::control();
    let typing = app
        .live
        .groups
        .get(row.at)
        .is_some_and(|group| app.live.active == row.at && !group.is_empty())
        || (app.live.groups.is_empty() && row.at == 0);
    // A row whose layout is no longer in use stays where it was while it is
    // pointed at or held, and can no longer be pressed.
    let available = app.in_use_available(row.at);
    let state = app.button_state(Target::InUse(row.at), available);
    let face = if typing {
        theme::accent_deep()
    } else {
        crate::theme::buttons().face(state)
    };
    let plate = looks::widget()
        .rest(looks::colour(face))
        .edge(1, looks::colour(theme::role_button_edge()))
        .corners(looks::rounded(theme::role_radius()));
    looks::paint(b.canvas, 1.0, |canvas, theme| {
        skin::button(
            canvas,
            theme,
            looks::area(row.area),
            &plate,
            looks::state(state).selected(typing),
        );
    });
    let Some(layout) = app.in_use.get(row.at) else {
        return;
    };
    b.text(
        row.name,
        &layout.name,
        if available {
            theme::role_text()
        } else {
            theme::role_text_muted()
        },
    );
    let note = if typing {
        crate::localization::message_with_detail(
            "layout-typing-code",
            &[("code", &layout.code())],
            "layout-typing-code-heading",
            &layout.code(),
        )
    } else {
        layout.code()
    };
    b.small(
        row.note,
        Align::Left,
        &note,
        if typing {
            theme::accent()
        } else {
            theme::role_text_muted()
        },
    );
    // The mark that takes this layout off is a button of its own, so it is the
    // one thing on the row that lights under the pointer by itself.
    let removable = app.in_use_removable(row.at);
    let mark_state = app.button_state(Target::Remove(row.at), removable);
    let style = ButtonStyle {
        edge: ButtonEdge::Flat {
            radius: theme::role_radius(),
        },
        ..crate::theme::button(Look::Plain, theme::text_size())
    };
    button(b.canvas, b.text, row.remove, "", &style, mark_state);
    icon::draw(
        b.canvas,
        row.remove.inset(5),
        &Common::Close,
        if removable {
            style.label
        } else {
            style.label_disabled
        },
    );
}

fn catalogue(b: &mut Brush<'_, '_>, app: &App, layout: &CatalogueLayout) {
    b.muted(layout.heading, t("Add a layout"));
    b.field(
        layout.search,
        layout.search_text,
        &app.search,
        app.searching,
        t("Search every layout this machine has"),
    );
    b.panel(layout.panel);
    if layout.rows.is_empty() {
        b.text(
            layout.note.inset_xy(10, 0),
            t("Nothing here is called that."),
            theme::role_text_muted(),
        );
    }
    for row in &layout.rows {
        let Some(choice) = app
            .matches
            .get(row.at)
            .and_then(|at| app.catalogue.get(*at))
        else {
            continue;
        };
        let _control = seeddesk_app_drawing::shown_text::control();
        let state = app.button_state(Target::Catalogue(row.entry), true);
        b.list_row(row.area, state, row.at == app.selected);
        let in_use = app
            .in_use
            .iter()
            .any(|entry| entry.layout == choice.layout && entry.variant == choice.variant);
        b.text(
            row.name,
            &choice.name,
            if in_use {
                theme::accent()
            } else {
                theme::role_text()
            },
        );
        b.small(
            row.code,
            Align::Right,
            &choice.code(),
            theme::role_text_muted(),
        );
    }
    layout.bar.paint(b.canvas, ScrollbarLook::standard());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyboard::fixture;
    use seeddesk_app_widgets::status_line::Tone;
    use seeddesk_app_widgets::tabs::DOCUMENT_GROUND;

    struct Frame(seeddesk_settings_ui::test_support::Frame);

    impl Frame {
        fn of(app: &App) -> Self {
            Self(
                seeddesk_settings_ui::test_support::Frame::render(
                    app.width,
                    app.height,
                    1,
                    |canvas| super::frame(canvas, app),
                )
                .with_keep(seeddesk_app_media::frame_png::keep),
            )
        }

        fn pixel(&self, x: i32, y: i32) -> u32 {
            self.0.pixel(x, y)
        }

        fn holds(&self, colour: u32, area: Rect) -> bool {
            self.0.holds(area, colour)
        }
    }

    #[test]
    fn the_whole_window_is_painted_rather_than_left_as_it_was() {
        let app = fixture::app();
        let frame = Frame::of(&app);
        assert!(frame.holds(
            theme::role_header(),
            Rect::new(0, 0, app.width, theme::header_height())
        ));
        assert!(frame.holds(DOCUMENT_GROUND, layout::compute(&app).status));
        assert!(frame.holds(
            theme::role_background(),
            Rect::new(0, 0, app.width, app.height)
        ));
    }

    #[test]
    fn the_layout_typing_now_is_the_one_thing_drawn_in_the_windows_own_colour() {
        let mut app = fixture::app();
        for keyboard in ["de", "de,us"] {
            app.keymap_changed(&fixture::keymap(keyboard));
            for width in [760, 1000, 1920] {
                app.resized(width, 700);
                let layout = layout::compute(&app);
                let frame = Frame::of(&app);
                assert!(frame.holds(theme::accent(), layout.typing_name),
                    "the current layout name stays visible beside the tabs and group count: {keyboard}, {width}");
            }
        }
    }

    #[test]
    fn a_button_under_the_pointer_wears_the_standard_tint_rather_than_a_colour_of_its_own() {
        let mut app = fixture::app();
        let layout = layout::compute(&app);
        let resting = Frame::of(&app);
        let idle = crate::theme::button(Look::Plain, theme::text_size())
            .palette
            .face(ButtonState::Idle);
        assert!(resting.holds(idle, layout.in_use.switch));
        app.hover = Some(Target::Switch);
        let hovered = Frame::of(&app);
        assert!(
            hovered.holds(seeddesk_app_ui::hover_tint_argb(idle), layout.in_use.switch),
            "the hovered face is the shared tint of the resting one"
        );
    }

    #[test]
    fn the_row_of_the_layout_typing_now_stands_out_from_the_others() {
        let mut app = fixture::app();
        app.in_use = fixture::in_use(&app, "de,us", ",");
        app.keymap_changed(&fixture::keymap("de,us"));
        let layout = layout::compute(&app);
        let frame = Frame::of(&app);
        assert!(frame.holds(theme::accent_deep(), layout.in_use.rows[0].area));
        assert!(!frame.holds(theme::accent_deep(), layout.in_use.rows[1].area));
    }

    #[test]
    fn a_refusal_is_drawn_in_the_colour_a_refusal_is_drawn_in() {
        let mut app = fixture::app();
        let layout = layout::compute(&app);
        app.in_use = fixture::in_use(&app, "de", "");
        app.press(
            f64::from(layout.in_use.rows[0].remove.x + 4),
            f64::from(layout.in_use.rows[0].remove.centre_y()),
        );
        app.release(
            f64::from(layout.in_use.rows[0].remove.x + 4),
            f64::from(layout.in_use.rows[0].remove.centre_y()),
        );
        assert!(app.message.is_trouble());
        let frame = Frame::of(&app);
        assert!(frame.holds(
            Style::document().inks.of(Tone::Trouble),
            status(&app, layout.status).message
        ));
    }

    #[test]
    fn the_answer_in_force_is_marked_and_explained_on_the_shutdown_keys_row() {
        use crate::keyboard::shutdown_shortcut::Choice;
        let mut app = fixture::shortcut_app(crate::keyboard::app::View::DesktopShortcuts);
        app.shortcuts.rows = vec![crate::keyboard::shortcuts::Row {
            application: crate::keyboard::desktop_shortcuts::CATEGORY.into(),
            id: "shutdown".into(),
            description: "Shut down".into(),
            trigger: Some("Super+Escape".into()),
            enabled: true,
            live: true,
            kind: "fixed".into(),
            group: "session".into(),
            ..Default::default()
        }];
        app.shortcuts.select(Some(0));
        app.super_escape.choice = Some(Choice::Ask);
        let frame = Frame::of(&app);
        let layout = crate::keyboard::shortcuts::layout(&app);
        let group = layout
            .super_escape
            .expect("the shutdown key offers its answers");
        let dot = seeddesk_app_widgets::choice::RadioStyle::standard().dot;
        let marked = group
            .answers
            .iter()
            .map(|answer| frame.holds(dot, answer.ring))
            .collect::<Vec<_>>();
        assert_eq!(marked, [false, true, false]);
        assert!(
            frame.holds(theme::role_text_muted(), layout.detail_text),
            "what the answer in force does is not written"
        );
    }

    #[test]
    fn the_line_along_the_bottom_stands_under_the_layouts_and_not_under_the_shortcuts() {
        let mut app = fixture::app();
        let corner = |app: &App| Frame::of(app).pixel(app.width - 1, app.height - 1);
        assert_eq!(
            corner(&app),
            DOCUMENT_GROUND,
            "the line along the bottom reaches the corner"
        );
        app.shortcuts.open = true;
        assert_eq!(
            corner(&app),
            theme::role_background(),
            "the shortcuts have a note of their own instead"
        );
    }
}
