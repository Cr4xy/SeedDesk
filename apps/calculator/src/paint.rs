//! Window painter: purely derives boxes from `crate::layout`, colours from `crate::theme`, and
//! content from `crate::analysis`, so painted pixels match compositor output.

use seeddesk_app_drawing::icon::{self, Common};
use seeddesk_app_drawing::looks;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_ui::ButtonPalette;
use seeddesk_app_widgets::chart::zoom;
use seeddesk_app_widgets::controls::{self, ButtonEdge, ButtonStyle, FieldStyle, Look};
use seeddesk_ui::appearance::skin;
use seeddesk_ui::ButtonState;

use crate::analysis::Outcome;
use crate::app::{App, HistoryId, Target};
use crate::canvas::Canvas;
use crate::geom::Rect;
use crate::keypad::{self, Tone};
use crate::layout::Layout;
use crate::plot::{self, View};
use crate::text::Align;
use crate::theme;
use seeddesk_app_drawing::widget::WidgetSource;

pub const WINDOW_DRAW: WidgetSource = widget_source!(Draw);

/// Per-frame plot refinement budget (12 ms): short enough to keep keystrokes responsive while
/// progressively refining multi-second plots.
pub const REFINING: std::time::Duration = std::time::Duration::from_millis(12);

/// Draws the window, refining the plot up to `deadline` (or fully if `None`); when
/// `Backdrop::on_card` is active, leaves plot pixels for GPU overlay/readback.
/// Returns whether another frame is needed for plot refinement or delayed busy feedback.
pub fn frame(canvas: &mut Canvas, app: &App, deadline: Option<std::time::Instant>) -> bool {
    let feedback_frame = app.begin_feedback_frame();
    app.request_plot(canvas.scale());
    let layout = app.layout();
    if app.shows_plot() && app.backdrop.on_card() {
        around(canvas, layout.stage, theme::role_background());
    } else {
        canvas.clear(theme::role_background());
    }
    typing_line(canvas, app, layout);
    let refining = if app.in_space() {
        space_plot(canvas, app);
        false
    } else if app.shows_plot() {
        plot::draw(
            canvas,
            &app.text,
            &View {
                area: layout.stage,
                analysis: &app.analysis,
                placed: app.plot_view(),
                pointer: pointer_over(app, layout.stage),
                backdrop: &app.backdrop,
                serial: app.analysis_revision,
                deadline,
                along: app.along,
            },
        )
    } else {
        history(canvas, app, layout);
        false
    };
    if let (true, Some(span)) = (app.shows_plot(), app.analysis.time_span()) {
        let state = if app.along_hold.is_some() {
            ButtonState::Pressed
        } else if app.time_slider().is_some_and(|slider| {
            app.pointer
                .is_some_and(|(x, y)| slider.area.holds_pixel(x, y))
        }) {
            ButtonState::Hovered
        } else {
            ButtonState::Idle
        };
        crate::time_slider::paint(
            canvas,
            &app.text,
            app.space_plot(),
            (span, app.along),
            state,
            (app.playing.is_some(), app.state_of(Target::Play)),
        );
    }
    if let (Some(from), Some(to)) = (app.boxing, app.pointer) {
        zoom::paint_box(canvas, zoom::dragged(from, to, layout.stage), theme::CURVE);
    }
    // After the plot, which is where the zeros a note may list are found.
    answer(canvas, app, layout);
    keypad(canvas, app, layout);
    layout.split.paint(
        canvas,
        app.keypad_split.look(),
        &theme::keypad_split_style(),
    );
    if let Some(standing) = &app.standing {
        standing.paint(canvas, &app.text);
    }
    refining || feedback_frame
}

fn space_plot(canvas: &mut Canvas, app: &App) {
    let chart = plot::chart(&app.plot_view());
    let on_card = app.backdrop.on_card();
    if on_card {
        chart.paint_frame_around_plot(canvas, &app.text, None);
    } else {
        chart.paint_frame(canvas, &app.text, None);
    }
    if let Some(spatial) = &app.analysis.space {
        let reach = app.analysis.time_span().map_or(f64::INFINITY, |span| {
            crate::time_slider::time(span, app.along)
        });
        let moving = app.orbit.held.is_some() || app.along_hold.is_some();
        crate::space::draw(
            canvas,
            &app.text,
            spatial,
            &app.orbit,
            chart.plot,
            (reach, moving, on_card),
        );
    }
    if app.analysis.drawing() == Some(crate::analysis::Drawing::Solid) && !on_card {
        // Every pixel of a shape in space is a ray through it, which only
        // the graphics card works out fast enough to turn.
        let style = theme::plot_chart();
        app.text.draw_in(
            canvas,
            chart.plot,
            Align::Centre,
            crate::locale::text("Shapes in space are drawn by the graphics card"),
            style.label_size,
            style.label,
        );
    }
    chart.paint_hint(canvas, &app.text, crate::locale::text(crate::space::HINT));
}

fn around(canvas: &mut Canvas, hole: Rect, colour: u32) {
    let (width, height) = canvas.size();
    let below = hole.bottom();
    let right = hole.right();
    canvas.fill(Rect::new(0, 0, width, hole.y), colour);
    canvas.fill(Rect::new(0, below, width, height - below), colour);
    canvas.fill(Rect::new(0, hole.y, hole.x, hole.height), colour);
    canvas.fill(Rect::new(right, hole.y, width - right, hole.height), colour);
}

/// The plot as one frame's painting sees it, for working out what is drawn
/// under the crosshair before anything is painted.
pub fn prepare_plot(app: &App, scale: i32, deadline: Option<std::time::Instant>) {
    app.request_plot(scale);
    let layout = app.layout();
    plot::prepare(
        &View {
            area: layout.stage,
            analysis: &app.analysis,
            placed: app.plot_view(),
            pointer: pointer_over(app, layout.stage),
            backdrop: &app.backdrop,
            serial: app.analysis_revision,
            deadline,
            along: app.along,
        },
        scale,
    );
}

fn pointer_over(app: &App, area: Rect) -> Option<(i32, i32)> {
    app.pointer
        .filter(|(x, y)| area.holds(f64::from(*x), f64::from(*y)))
}

pub const TYPING_DRAW: WidgetSource = widget_source!(Draw);

pub const TYPING_HINT: &str = "type a calculation — an x or a y draws it";

fn typing_line(canvas: &mut Canvas, app: &App, layout: Layout) {
    let content = controls::field_text_area(layout.field);
    let trouble = app.analysis.trouble_span();
    let mut style = FieldStyle {
        size: theme::typing_text_size(),
        hint_with_keys: true,
        ..FieldStyle::standard()
    };
    if trouble.is_some() {
        style.edge = theme::role_trouble();
        style.focused_edge = theme::role_trouble();
    }
    controls::styled_field_box(
        canvas,
        &app.numerals,
        layout.field,
        content,
        &app.line.inner,
        !app.history_focus,
        crate::locale::text(TYPING_HINT),
        &style,
    );
    if let Some(span) = trouble {
        seeddesk_app_widgets::field_input::mark_span(
            canvas,
            &app.numerals,
            &app.line.inner,
            content,
            style.size,
            span,
            theme::role_trouble(),
        );
    }
}

pub const ANSWER_DRAW: WidgetSource = widget_source!(Draw);
pub const NOTE_DRAW: WidgetSource = widget_source!(Draw);

fn answer(canvas: &mut Canvas, app: &App, layout: Layout) {
    let _control = app
        .answer_can_be_copied()
        .then(seeddesk_app_drawing::shown_text::control);
    let colour = match app.analysis.outcome {
        Outcome::Trouble { .. } => theme::role_trouble(),
        Outcome::Value(_) | Outcome::Complex { .. } | Outcome::Truth(_) | Outcome::Credit => {
            theme::role_answer()
        }
        _ => theme::role_text_muted(),
    };
    let area = layout.answer.inset_xy(theme::role_padding(), 0);
    if app.analysis.is_plain_answer() {
        app.numerals.draw_in(
            canvas,
            area,
            Align::Right,
            &app.answer_text(),
            theme::answer_text_size(),
            colour,
        );
    } else {
        worded_answer(canvas, app, area, &app.answer_text(), colour);
    }
    if let Some(note) = note(app) {
        app.text.draw_in(
            canvas,
            layout.note.inset_xy(theme::role_padding(), 0),
            Align::Right,
            &note,
            theme::small_text_size(),
            theme::role_text_faint(),
        );
    }
}

/// Wraps only up to `rows + 1` lines so arbitrarily long answers stay O(1) per frame; display
/// truncation with an ellipsis leaves full text intact for copy and Point at...
fn worded_answer(canvas: &mut Canvas, app: &App, area: Rect, words: &str, colour: u32) {
    let size = theme::text_size();
    let height = app.text.line_height(size).max(1);
    let rows = usize::try_from(area.height / height).unwrap_or(0).max(1);
    let mut lines: Vec<String> = crate::text::wrapped_lines(
        &app.text,
        words.chars(),
        area.width,
        size,
        crate::text::WrapState::default(),
    )
    .take(rows + 1)
    .collect();
    if lines.len() <= 1 {
        app.text
            .draw_in(canvas, area, Align::Right, words, size, colour);
        return;
    }
    if lines.len() > rows {
        // What is left goes onto the last line, for drawing to shorten.
        let rest = lines.split_off(rows - 1).join(" ");
        lines.push(rest);
    }
    let count = i32::try_from(lines.len()).unwrap_or(1);
    let top = area.y + (area.height - height * count) / 2;
    for (index, line) in (0..).zip(&lines) {
        app.text.draw_in(
            canvas,
            Rect::new(area.x, top + height * index, area.width, height),
            Align::Right,
            line,
            size,
            colour,
        );
    }
}

/// Returns the sub-answer note for painting and Point at...: search commentary or
/// `convert:`/`days:` syntax hints.
pub fn note(app: &App) -> Option<String> {
    app.note_text().or_else(|| {
        // The same word the line is read by: the colon makes it a question,
        // so a name `convert` or `days` stays a name.
        let help = match app.line.text().split_whitespace().next()? {
            "convert:" => QUERY_UNITS,
            "days:" => QUERY_DATES,
            _ => return None,
        };
        Some(crate::locale::text(help).to_owned())
    })
}

pub const QUERY_UNITS: &str = "Units: mm cm m km in ft yd mi · g kg oz lb · s min h";
pub const QUERY_DATES: &str = "Dates as YYYY-MM-DD, years 0001 to 9999";

pub const HISTORY_DRAW: WidgetSource = widget_source!(Draw);

/// The list of what has been worked out, newest at the top.
fn history(canvas: &mut Canvas, app: &App, layout: Layout) {
    let panel = looks::widget()
        .rest(looks::colour(theme::role_panel()))
        .corners(looks::rounded(theme::role_key_radius()));
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::card(
            canvas,
            theme,
            looks::area(layout.stage),
            &panel,
            skin::State::REST,
        );
    });
    if app.history.is_empty() {
        let stage = layout.stage;
        let middle = stage.y + stage.height / 2;
        let first = app.text.line_height(theme::text_size());
        app.text.draw_in(
            canvas,
            Rect::new(stage.x, middle - first, stage.width, first).intersect(stage),
            Align::Centre,
            crate::locale::text("what you work out is kept here"),
            theme::text_size(),
            theme::role_text_faint(),
        );
        app.text.draw_in(
            canvas,
            Rect::new(
                stage.x,
                middle,
                stage.width,
                app.text.line_height(theme::small_text_size()),
            )
            .intersect(stage),
            Align::Centre,
            crate::locale::text(QUERY_EXAMPLES),
            theme::small_text_size(),
            theme::role_text_faint(),
        );
        return;
    }
    canvas.clipped(layout.stage, |canvas| {
        for (id, row) in app.visible_history() {
            let _control = seeddesk_app_drawing::shown_text::control();
            let entry = &app.history[id.0];
            let style = seeddesk_app_widgets::table::TableStyle {
                ground: theme::role_panel(),
                alternate: Some(theme::role_history_line()),
                hovered: theme::role_history_hovered(),
                ..seeddesk_app_widgets::table::TableStyle::standard()
            };
            seeddesk_app_widgets::table::paint_row(
                canvas,
                row,
                id.0,
                seeddesk_app_widgets::table::RowLook {
                    selected: app.history_focus && app.history_cursor == Some(id),
                    focused: app.history_focus && app.history_cursor == Some(id),
                    hovered: app.state_of(Target::History(id)) != ButtonState::Idle,
                    ..Default::default()
                },
                &style,
            );
            let (left, right) = crate::layout::history_words(row);
            app.text.draw_in(
                canvas,
                left,
                Align::Left,
                &entry.input,
                theme::text_size(),
                theme::role_text_muted(),
            );
            app.text.draw_in(
                canvas,
                right,
                Align::Right,
                &entry.shown_answer(),
                theme::text_size(),
                theme::role_answer(),
            );
            history_copy(canvas, app, id, row);
        }
    });
    app.history_bar()
        .paint(canvas, seeddesk_app_widgets::scrollbar::Look::standard());
}

pub const QUERY_EXAMPLES: &str = "try convert: 12 in to cm or days: 2028-02-28 to 2028-03-02";

/// The button at the end of one line of the list that copies the answer the
/// line keeps: only its mark at rest, so a column of them does not read as a
/// column of buttons, and the shared button face under the pointer.
fn history_copy(canvas: &mut Canvas, app: &App, id: HistoryId, row: Rect) {
    let style = ButtonStyle {
        edge: ButtonEdge::Flat {
            radius: theme::role_key_radius(),
        },
        ..ButtonStyle::standard(Look::Plain)
    };
    controls::quiet_button(
        canvas,
        crate::layout::history_copy(row),
        &style,
        app.state_of(Target::HistoryCopy(id)),
        |canvas, inside, ink| {
            let mark = inside.inset(inside.height.min(inside.width) / 4);
            icon::draw(canvas, mark, &Common::Copy, ink);
        },
    );
}

pub const KEYPAD_DRAW: WidgetSource = widget_source!(Draw);

fn keypad(canvas: &mut Canvas, app: &App, layout: Layout) {
    for (index, key) in keypad::KEYS.iter().enumerate() {
        let label = keypad::label(index, app.angle);
        // The angle key is a switch, so it wears the accent while it is on the
        // mode that is not the ordinary one.
        let on = key.action == keypad::Action::Angle && app.angle != crate::eval::Angle::default();
        controls::button(
            canvas,
            &app.text,
            keypad::area_of(layout.keypad, index),
            label,
            &key_style(key.tone, label, on),
            app.state_of(Target::Key(index)),
        );
    }
}

/// How one key is drawn: the shared button, flat, in the colours of what the
/// key is for, with a word set smaller than a sign.
fn key_style(tone: Tone, label: &str, on: bool) -> ButtonStyle {
    let palette = match tone {
        Tone::Digit | Tone::Clear => {
            ButtonPalette::new(theme::role_key(), theme::key_pressed(), theme::role_key())
        }
        Tone::Operator | Tone::Name | Tone::Toggle => ButtonPalette::new(
            theme::role_key_operator(),
            theme::key_operator_pressed(),
            theme::role_key_operator(),
        ),
    };
    let ink = match tone {
        Tone::Digit | Tone::Operator => theme::role_key_text(),
        Tone::Name | Tone::Toggle => theme::role_key_name_text(),
        Tone::Clear => theme::role_key_clear_text(),
    };
    ButtonStyle {
        palette,
        edge: if on {
            ButtonEdge::Outlined {
                radius: theme::role_key_radius(),
                width: 1,
                colour: theme::key_accent(),
            }
        } else {
            ButtonEdge::Flat {
                radius: theme::role_key_radius(),
            }
        },
        label: ink,
        label_disabled: ink,
        label_size: if label.chars().count() > 1 {
            theme::key_small_text_size()
        } else {
            theme::key_text_size()
        },
        label_inset: 0,
    }
}

#[cfg(test)]
mod tests {
    include!("style_gallery.rs");
    use super::frame;
    use crate::app::{App, Key, Target};
    use crate::canvas::Canvas;
    use crate::geom::Rect;
    use crate::keypad;
    use crate::test_support::{self, click_at, key_index, move_to_centre, record_numbers, Surface};
    use crate::theme;
    use seeddesk_app_widgets::field_input::Host;
    use seeddesk_app_widgets::theme as shared;
    use seeddesk_ui::hover_tint_argb;

    const WIDTH: i32 = theme::INITIAL_WIDTH;
    const HEIGHT: i32 = theme::INITIAL_HEIGHT;

    struct Window {
        bytes: Vec<u8>,
        app: App,
    }

    impl Window {
        fn new() -> Self {
            Self::typing("")
        }

        fn typing(input: &str) -> Self {
            Self {
                bytes: vec![0; (WIDTH * HEIGHT * 4) as usize],
                app: test_support::sized_app(WIDTH, HEIGHT, input),
            }
        }

        fn paint(&mut self) {
            let mut canvas = Canvas::new(&mut self.bytes, WIDTH, HEIGHT, 1);
            frame(&mut canvas, &self.app, None);
            seeddesk_app_media::frame_png::keep(&self.bytes, WIDTH, HEIGHT, 1);
        }

        fn ink(&self, area: Rect, colour: u32) -> usize {
            test_support::count_bytes_where(&self.bytes, WIDTH, HEIGHT, area, |c| c == colour)
        }

        fn drawn(&self, area: Rect, background: u32) -> usize {
            test_support::count_bytes_where(&self.bytes, WIDTH, HEIGHT, area, |c| c != background)
        }
    }

    #[test]
    fn scrolled_rows_paint_press_and_describe_the_same_entries() {
        let mut window = Window::typing("0");
        record_numbers(&mut window.app, 0..50);
        window
            .app
            .history_scroll
            .set(7, window.app.history_extent());
        window.app.resized(WIDTH, HEIGHT);
        window.paint();
        let layout = window.app.layout();
        let mut expected = Surface::new(WIDTH, HEIGHT);
        let mut canvas = expected.canvas();
        canvas.clipped(layout.stage, |canvas| {
            for (id, row) in window.app.visible_history() {
                canvas.fill(
                    row,
                    if id.0 % 2 == 1 {
                        theme::role_history_line()
                    } else {
                        theme::role_panel()
                    },
                );
                let (left, right) = crate::layout::history_words(row);
                window.app.text.draw_in(
                    canvas,
                    left,
                    crate::text::Align::Left,
                    &window.app.history[id.0].input,
                    theme::text_size(),
                    theme::role_text_muted(),
                );
                window.app.text.draw_in(
                    canvas,
                    right,
                    crate::text::Align::Right,
                    &window.app.history[id.0].shown_answer(),
                    theme::text_size(),
                    theme::role_answer(),
                );
                super::history_copy(canvas, &window.app, id, row);
            }
        });
        let (cut_id, cut) = window.app.visible_history().last().unwrap();
        assert!(cut.height < theme::history_row_height());
        let cut_ground = if cut_id.0 % 2 == 1 {
            theme::role_history_line()
        } else {
            theme::role_panel()
        };
        let mut cut_ink = 0;
        let rows = crate::layout::history_area(layout.stage);
        for y in rows.y..rows.bottom() {
            for x in rows.x..rows.right() {
                let at = ((y * WIDTH + x) * 4) as usize;
                let want = &expected.bytes[at..at + 4];
                let got = &window.bytes[at..at + 4];
                // Exact equality includes antialiased glyph edges and detects
                // both missing text and extra ink from centring in a cut row.
                assert_eq!(want, got, "history text at {x}, {y}");
                if cut.holds_pixel(x, y) && want != cut_ground.to_le_bytes() {
                    cut_ink += 1;
                }
            }
        }
        assert!(
            cut_ink > 0,
            "the cut row {cut:?} exposes part of its full text band"
        );
        let inventory = crate::inspect::inventory(&window.app, 256);
        for (id, row) in window.app.visible_history() {
            let payload =
                crate::inspect::payload(&window.app, f64::from(row.x + 1), f64::from(row.y + 1))
                    .unwrap();
            let label = format!(
                "{} — {}",
                window.app.history[id.0].input,
                window.app.history[id.0].shown_answer()
            );
            assert!(payload
                .nodes
                .iter()
                .any(|n| n.role == "list-item" && n.label == label));
            assert!(inventory
                .nodes
                .iter()
                .any(|n| n.role == "list-item" && n.label == label));
        }
        let (id, row) = window.app.visible_history().next().unwrap();
        let expected = window.app.history[id.0].input.clone();
        click_at(&mut window.app, f64::from(row.x + 1), f64::from(row.y + 1));
        assert_eq!(window.app.line.text(), expected);
    }

    #[test]
    fn an_unfocused_history_cursor_does_not_paint_selection() {
        let mut window = Window::typing("12");
        window.app.record();
        // Unfocus so the wall-clock blinking caret cannot cause a spurious pixel diff.
        window.app.line.inner.set_window_focused(false);
        window.paint();
        let before = window.bytes.clone();
        window.app.history_cursor = Some(crate::app::HistoryId(0));
        window.paint();
        assert_eq!(window.bytes, before);
    }

    #[test]
    fn an_empty_window_shows_where_to_type_and_a_keypad_to_type_with() {
        let mut window = Window::new();
        window.paint();
        let layout = window.app.layout();
        assert!(
            window.drawn(layout.field, shared::role_field()) > 100,
            "the line says what it is for"
        );
        assert!(
            window.ink(layout.keypad, theme::role_key()) > 1000,
            "the digits"
        );
        assert!(
            window.ink(layout.keypad, theme::role_key_operator()) > 1000,
            "and the operators, in their own colour"
        );
        assert!(
            window.drawn(layout.stage, theme::role_panel()) > 50,
            "and the list says it is waiting"
        );
    }

    #[test]
    fn what_is_typed_is_shown_with_its_answer() {
        let mut window = Window::typing("6*7");
        window.paint();
        let layout = window.app.layout();
        assert!(
            window.drawn(layout.field, shared::role_field()) > 60,
            "the line"
        );
        assert!(
            window.ink(layout.answer, theme::role_answer()) > 40,
            "and the answer, in the answer's own colour"
        );
        assert!(
            window.ink(layout.field, shared::role_caret()) > 20,
            "and a caret"
        );
    }

    #[test]
    fn a_line_that_cannot_be_read_is_marked_where_it_is_wrong() {
        let mut window = Window::typing("2+foo");
        window.paint();
        let layout = window.app.layout();
        assert!(
            window.ink(layout.answer, theme::role_trouble()) > 30,
            "the message is in the colour of a failure"
        );
        let (start, end) = window.app.analysis.trouble_span().expect("a fault");
        assert_eq!(&window.app.line.text()[start..end], "foo");
        let (from, to) = window.app.text_field().expect("the line").span(start, end);
        let mark = Rect::new(from, layout.field.bottom() - 5, to - from, 2);
        assert_eq!(
            window.ink(mark, theme::role_trouble()),
            (to - from) as usize * 2,
            "and the part it is about is underlined"
        );
        let before = Rect::new(layout.field.x + 8, mark.y, from - layout.field.x - 9, 2);
        assert_eq!(
            window.ink(before, theme::role_trouble()),
            0,
            "and nothing before it"
        );
        assert_eq!(
            window.ink(
                Rect::new(layout.field.x + 20, layout.field.y, 1, 1),
                theme::role_trouble()
            ),
            1,
            "the edge says the line cannot be read"
        );
    }

    #[test]
    fn a_selection_is_drawn_behind_the_line() {
        let mut window = Window::typing("123");
        window.app.line.select_all();
        window.paint();
        let layout = window.app.layout();
        assert!(window.ink(layout.field, shared::field_selection()) > 100);
    }

    #[test]
    fn a_name_puts_a_plot_where_the_list_was() {
        let mut window = Window::typing("x^2");
        window.paint();
        let layout = window.app.layout();
        assert!(
            window.ink(layout.stage, theme::role_plot_background()) > 1000,
            "the stage became a plot"
        );
        assert!(window.ink(layout.stage, theme::CURVE) > 50, "with a curve");
        assert!(
            window.ink(layout.stage, theme::role_panel()) < 100,
            "and not the list's panel, which would have filled the whole stage"
        );
    }

    #[test]
    fn what_has_been_worked_out_is_listed_under_the_answer() {
        let mut window = Window::typing("6*7");
        window.app.key(Key::Enter);
        window.paint();
        let layout = window.app.layout();
        let row = crate::layout::history_row(layout.stage, 0);
        let (left, right) = crate::layout::history_words(row);
        assert!(
            window.drawn(right, theme::role_panel()) > 20,
            "the answer stands beside the line it came from"
        );
        assert!(
            window.drawn(left, theme::role_panel()) > 20,
            "and the line it came from is beside it"
        );
        assert!(
            window.ink(right, theme::role_answer()) > 3,
            "in the answer's colour"
        );
    }

    #[test]
    fn the_key_under_the_pointer_is_drawn_as_the_one_under_the_pointer() {
        let mut window = Window::new();
        let area = keypad::area_of(window.app.layout().keypad, 0);
        move_to_centre(&mut window.app, area);
        assert_eq!(window.app.hovered(), Some(Target::Key(0)));
        window.paint();
        assert!(window.ink(area, hover_tint_argb(theme::role_key())) > 200);
        window.app.press();
        window.paint();
        assert!(window.ink(area, theme::key_pressed()) > 200);
    }

    #[test]
    fn the_angle_key_wears_its_accent_while_it_is_on_degrees() {
        let mut window = Window::new();
        let area = keypad::area_of(window.app.layout().keypad, key_index(keypad::Action::Angle));
        window.paint();
        assert_eq!(window.ink(area, theme::key_accent()), 0);
        window.app.act(keypad::Action::Angle);
        window.paint();
        assert!(
            window.ink(area, theme::key_accent()) > 40,
            "the switch is on"
        );
    }

    #[test]
    fn a_window_squeezed_to_its_smallest_still_paints_every_part_of_itself() {
        let mut window = Window::typing("x^2+y^2=9");
        window.app.resized(
            i32::try_from(theme::MINIMUM_WIDTH).expect("a small window"),
            i32::try_from(theme::MINIMUM_HEIGHT).expect("a small window"),
        );
        // Painting into a buffer of the original size proves only that nothing
        // ran off the end of the arithmetic; the assertion is that it drew.
        window.paint();
        let layout = window.app.layout();
        assert!(window.drawn(layout.field, theme::role_background()) > 50);
        assert!(window.drawn(layout.keypad, theme::role_background()) > 500);
    }
}
