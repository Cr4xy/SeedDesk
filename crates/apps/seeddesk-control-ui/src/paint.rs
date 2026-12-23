//! Draws a form using the host window's shared button, field, radio, checkbox, and combobox
//! primitives so it matches its window.
//! Open dropdown lists paint over all other rows.

use crate::form::{App, Row, RowKind};
use crate::shared::choice::{self, RadioStyle};
use crate::shared::combobox;
use crate::shared::controls::{
    self, ButtonEdge, ButtonStyle, CheckBoxStyle, FieldStyle, WrappedLabel,
};
use crate::shared::number_field;
use crate::shared::scrollbar::Look;
use crate::shared::{
    canvas::Canvas,
    date_picker,
    geom::Rect,
    icon::{self, Picture, Sketch},
    text::Align,
    widget::WidgetSource,
    widget_source,
};
use crate::theme::{self, Palette};
use seeddesk_app_ui::ButtonPalette;
use seeddesk_ui::ButtonState;

pub const DRAW: WidgetSource = widget_source!(Draw);

/// The warning sign drawn at the start of a [`RowKind::Warning`] band: a
/// stroked triangle with an exclamation mark inside so it reads clearly in
/// both filled and outlined icon styles.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct WarningSign;

impl Picture for WarningSign {
    fn sketch(&self, sketch: &mut Sketch) {
        sketch.stroke(
            &[(0.50, 0.11), (0.91, 0.87), (0.09, 0.87), (0.50, 0.11)],
            0.09,
        );
        sketch.stroke(&[(0.50, 0.37), (0.50, 0.55)], 0.09);
        sketch.stroke(&[(0.50, 0.72)], 0.095);
    }
}

/// Where a warning row's warning sign stands: inset by `padding` from the left
/// edge, vertically centred on the row's first line of text.
pub(crate) fn warning_sign_in(rect: Rect, padding: i32) -> Rect {
    let inset = theme::button_row_extra() / 2;
    let line = theme::line_height();
    let size = (theme::choice_inset() - 8)
        .max(theme::radio_size())
        .min(line);
    Rect::new(
        rect.x + padding,
        rect.y + inset + (line - size) / 2,
        size,
        size,
    )
}

fn button_style(palette: &Palette, focused: bool) -> ButtonStyle {
    ButtonStyle {
        label_size: theme::body_pixels(),
        label_inset: theme::row_padding(),
        ..palette.button
    }
    .focused(focused)
}

/// Option rows omit the resting button face so option lists read as one group, showing only hover
/// tint and pressed state.
fn option_style(palette: &Palette, focused: bool) -> ButtonStyle {
    let button = button_style(palette, false);
    let edge = match button.edge {
        ButtonEdge::Outlined { radius, width, .. } => ButtonEdge::Outlined {
            radius,
            width,
            colour: palette.background,
        },
        edge => edge,
    };
    ButtonStyle {
        palette: ButtonPalette::new(
            palette.background,
            button.palette.face(ButtonState::Pressed),
            palette.background,
        ),
        edge,
        ..button
    }
    .focused(focused)
}

fn label_layout(app: &App, row: &Row, rect: Rect) -> WrappedLabel {
    let lead = if row.kind.marked() {
        theme::choice_inset()
    } else if app.label_height(row) == theme::line_height() {
        // A button wider than its few words has them in its middle.
        let words = app.text.measure(&row.label, theme::body_pixels());
        ((rect.width - theme::row_padding() * 2 - words) / 2).max(0)
    } else {
        0
    };
    WrappedLabel {
        top: theme::button_label_inset(),
        line_height: theme::line_height(),
        lead,
    }
}

fn field_style(palette: &Palette) -> FieldStyle {
    FieldStyle {
        size: theme::body_pixels(),
        ..palette.field
    }
}

fn radio_style(palette: &Palette) -> RadioStyle {
    RadioStyle {
        size: theme::radio_size(),
        ring: palette.muted,
        chosen_ring: palette.chosen,
        dot: palette.chosen,
        disabled: palette.muted,
        face: palette.field.face,
        ..RadioStyle::standard()
    }
}

/// Top inset for a group heading: extra row height minus the bottom padding reserved for its rule,
/// separating it from the preceding section.
pub(crate) fn group_heading_inset() -> i32 {
    theme::group_heading_row_extra() - theme::row_padding()
}

pub(crate) fn group_rule(rect: Rect, lines: usize, padding: i32) -> Rect {
    let below = rect.y + group_heading_inset() + lines as i32 * theme::group_heading_line_height();
    Rect::new(
        rect.x + padding,
        below + theme::row_padding() / 2,
        (rect.width - padding * 2).max(0),
        1,
    )
}

pub(crate) fn mark_in(rect: Rect, padding: i32) -> Rect {
    choice::ring_in(
        Rect::new(rect.x + padding, rect.y, theme::radio_size(), rect.height),
        &RadioStyle {
            size: theme::radio_size(),
            ..RadioStyle::standard()
        },
    )
}

pub fn frame(canvas: &mut Canvas, app: &App) {
    let palette = (app.current_style().palette)();
    let corner = app.current_style().corner();
    let line = theme::line_height();
    let padding = theme::row_padding();
    canvas.clear(palette.background);
    if app.current_style().titled {
        let margin = app.current_style().side_margin();
        app.text.heading().draw_in(
            canvas,
            Rect::new(
                margin,
                theme::notice_inset(),
                app.width - margin * 2,
                theme::title_height(),
            ),
            Align::Left,
            &app.view.title,
            theme::title_pixels(),
            palette.text,
        );
    }
    let viewport = app.content_viewport();
    canvas.clipped(viewport, |canvas| {
        for (index, rect) in app.layout() {
            let row = &app.view.rows[index];
            let focused = app.focus.as_ref() == Some(&row.id);
            let (inset, color, size) = match row.kind {
                RowKind::Button => {
                    controls::wrapped_button(
                        canvas,
                        &app.text,
                        rect,
                        &row.label,
                        &button_style(&palette, focused),
                        app.state(row),
                        label_layout(app, row, rect),
                    );
                    continue;
                }
                RowKind::Choice(chosen) => {
                    controls::wrapped_button(
                        canvas,
                        &app.text,
                        rect,
                        &row.label,
                        &option_style(&palette, focused),
                        app.state(row),
                        label_layout(app, row, rect),
                    );
                    let style = radio_style(&palette);
                    choice::radio_mark(
                        canvas,
                        mark_in(rect, padding),
                        chosen,
                        app.state(row),
                        &style,
                    );
                    continue;
                }
                RowKind::Check(on) => {
                    controls::wrapped_button(
                        canvas,
                        &app.text,
                        rect,
                        &row.label,
                        &option_style(&palette, focused),
                        app.state(row),
                        label_layout(app, row, rect),
                    );
                    // The shared check box, square and ticked, standing where
                    // an option's ring would: on or off is never drawn as one
                    // answer out of several.
                    controls::check_box_square(
                        canvas,
                        mark_in(rect, padding),
                        on,
                        app.state(row),
                        &CheckBoxStyle::standard(),
                    );
                    continue;
                }
                RowKind::Warning => {
                    let inset = theme::button_row_extra() / 2;
                    let border = seeddesk_ui::appearance::metric(2).max(1);
                    canvas.fill_outlined(
                        rect,
                        corner,
                        border,
                        palette.warning_edge,
                        palette.notice,
                    );
                    icon::draw(
                        canvas,
                        warning_sign_in(rect, padding),
                        &WarningSign,
                        palette.warning_edge,
                    );
                    let left = rect.x + padding + theme::choice_inset();
                    let width = rect.right() - padding - left;
                    let words = app.wrapped_row(row, width);
                    for (line_index, value) in words.iter().enumerate() {
                        let y = rect.y + inset + line_index as i32 * line;
                        if y + line <= viewport.y || y >= viewport.bottom() {
                            continue;
                        }
                        app.text.bold().draw_in(
                            canvas,
                            Rect::new(left, y, width, line),
                            Align::Left,
                            value,
                            App::words_pixels(row),
                            palette.notice_text,
                        );
                    }
                    continue;
                }
                RowKind::Heading => (
                    theme::heading_row_extra() / 2,
                    palette.heading,
                    App::words_pixels(row),
                ),
                RowKind::GroupHeading => (
                    group_heading_inset(),
                    palette.heading,
                    App::words_pixels(row),
                ),
                RowKind::Field(_)
                | RowKind::Picker(_)
                | RowKind::Number(_)
                | RowKind::Dropdown(_) => {
                    // The words over a box that takes nothing go grey with it.
                    let ink = if app.enabled(row) {
                        palette.text
                    } else {
                        palette.muted
                    };
                    (0, ink, App::words_pixels(row))
                }
                RowKind::Text => (0, palette.muted, App::words_pixels(row)),
            };
            let left = rect.x + padding;
            let width = rect.right() - padding - left;
            let line = App::line_of(row);
            let words = app.wrapped_row(row, width);
            if row.kind == RowKind::GroupHeading {
                canvas.fill(group_rule(rect, words.len(), padding), palette.muted);
            }
            for (index, value) in words.iter().enumerate() {
                let y = rect.y + inset + index as i32 * line;
                if y + line <= viewport.y || y >= viewport.bottom() {
                    continue;
                }
                app.text.draw_in(
                    canvas,
                    Rect::new(left, y, width, line),
                    Align::Left,
                    value,
                    size,
                    color,
                );
            }
            if let (Some(number), Some(layout)) =
                (app.numbers.get(&row.id), app.number_layout(row, rect))
            {
                let hovered = app
                    .pointer_on_rows()
                    .and_then(|(x, y)| layout.hit(x, y))
                    .filter(|_| app.enabled(row));
                number_field::paint(
                    canvas,
                    &app.text,
                    &layout,
                    number,
                    number_field::Look {
                        enabled: app.enabled(row),
                        focused,
                        hovered,
                        pressed: hovered.filter(|_| app.pressed.as_ref() == Some(&row.id)),
                    },
                    &app.number_style(),
                );
            }
            if let (Some(field), RowKind::Dropdown(dropdown)) =
                (app.dropdown_field(index, rect), &row.kind)
            {
                let (words, answer) = dropdown.shown();
                let style = field_style(&palette);
                // While nothing is chosen the field says so in the hint's
                // colour, as an empty text field's placeholder does.
                let style = if answer {
                    style
                } else {
                    controls::FieldStyle {
                        ink: style.hint,
                        ..style
                    }
                };
                combobox::field(
                    canvas,
                    &app.text,
                    field,
                    words,
                    app.dropdown_look(index, field),
                    &style,
                );
            }
            if let Some(field) = app.fields.get(&row.id).filter(|_| row.kind.is_field()) {
                let (area, content) = (app.field_box(row, rect), app.field_text_box(row, rect));
                let style = field_style(&palette);
                if app.enabled(row) {
                    controls::styled_field_box(
                        canvas, &app.text, area, content, field, focused, "", &style,
                    );
                } else if field.is_sensitive() {
                    // Its trusted face is the shared box's to draw, disabled too.
                    controls::disabled_field_box(canvas, &app.text, area, content, field, "");
                } else {
                    controls::disabled_field_frame(canvas, area, &style);
                    FieldStyle {
                        ink: style.hint,
                        ..style
                    }
                    .paint_line(canvas, &app.text, content, field, false);
                }
                if let (Some(button), RowKind::Picker(picker)) =
                    (app.picker_button(index, rect), &row.kind)
                {
                    date_picker::paint_button(
                        canvas,
                        button,
                        picker.kind,
                        app.picker_button_state(index, button),
                        app.picker_open_on(&row.id),
                    );
                }
            }
        }
    });
    if let Some((rect, lines)) = app.notice_layout() {
        canvas.fill_rounded(rect, corner, palette.notice);
        for (index, text) in lines.iter().enumerate() {
            let y = rect.y + theme::notice_inset() + index as i32 * line;
            if y + line > rect.bottom() {
                break;
            }
            app.text.draw_in(
                canvas,
                Rect::new(
                    rect.x + theme::notice_padding(),
                    y,
                    rect.width - theme::notice_padding() * 2,
                    line,
                ),
                Align::Left,
                text,
                theme::body_pixels(),
                palette.notice_text,
            );
        }
    }
    // A visible track communicates that the form continues below what shows.
    app.scrollbar().paint(
        canvas,
        Look {
            track: Some(palette.track),
            thumb: palette.thumb,
            radius: app.current_style().track_corner(),
        },
    );
    if let Some((index, rect)) = app
        .layout()
        .into_iter()
        .find(|(index, _)| app.focus.as_ref() == Some(&app.view.rows[*index].id))
    {
        if let Some(number) = app.numbers.get(&app.view.rows[index].id) {
            if let Some(note) = number.adjustment_note() {
                let (width, height) = canvas.size();
                crate::shared::tooltip::lay_out(
                    &app.text,
                    &crate::shared::tooltip::Tip::words(note),
                    app.visible_rect(rect),
                    Rect::new(0, 0, width, height),
                    crate::shared::tooltip::Style::standard(),
                )
                .paint(canvas, &app.text);
            }
        }
    }
    if let Some((picker, layout)) = app.open_picker() {
        picker.paint(canvas, &app.text, &layout);
    }
    if let Some((dropdown, open, list)) = app.open_dropdown() {
        combobox::options(
            canvas,
            &app.text,
            &list,
            |index| {
                dropdown
                    .options
                    .get(index)
                    .map(|option| option.label.as_str())
            },
            open.highlighted(),
            dropdown.chosen.unwrap_or(usize::MAX),
        );
    }
    if let Some(question) = app.leaving.question() {
        question.paint(canvas, &app.text);
    }
}

#[cfg(test)]
mod tests {
    include!("style_gallery.rs");
    use super::{button_style, frame, label_layout};
    use crate::form::{Action, App, Model, Row, RowKind, View};
    use crate::shared::canvas::Canvas;
    use crate::shared::controls::{ButtonEdge, CheckBoxStyle};
    use crate::shared::geom::Rect;
    use crate::shared::text::Text;
    use crate::theme::{self, Style};
    use seeddesk_ui::{hover_tint_argb, ButtonState};

    /// A label too long for one line of a narrow form.
    const SENTENCE: &str =
        "Set the time from the network rather than from the clock this machine keeps";

    struct Quiet(View);
    impl Model for Quiet {
        fn view(&self) -> View {
            self.0.clone()
        }
        fn action(&mut self, _: Action) {}
        fn refresh(&mut self) {}
    }

    fn app(rows: Vec<Row>) -> App {
        let view = View {
            title: "Date & Time".into(),
            rows,
            notice: None,
        };
        let mut app = App::new(
            Text::new().expect("the compiled-in font parses"),
            "Date & Time",
            Box::new(Quiet(view)),
            Box::new(|| {}),
            Style::WINDOW,
        );
        app.resized(420, 480);
        app
    }

    /// The form drawn once, kept for a person to look at, and read back.
    fn painted(app: &App) -> Vec<u8> {
        let mut bytes = vec![0_u8; usize::try_from(app.width * app.height * 4).expect("a frame")];
        frame(&mut Canvas::new(&mut bytes, app.width, app.height, 1), app);
        crate::shared::frame_png::keep(&bytes, app.width, app.height, 1);
        bytes
    }

    #[test]
    fn oversized_reading_ink_stays_inside_the_content_viewport() {
        let mut app = app(vec![Row::text(
            "status",
            (0..60)
                .map(|i| format!("Installed application {i}\n"))
                .collect::<String>(),
        )]);
        app.resized(850, 622);
        app.scroll_by(15);
        let palette = (app.style.palette)();
        let viewport = app.content_viewport();
        let mut bytes = painted(&app);
        assert!(inked(&app, &mut bytes, viewport, palette.muted));
        // The translated row origin lies above the title. The clip prevents
        // all its offscreen lines from painting there or below the viewport.
        assert_eq!(
            at(&app, &mut bytes, viewport.x + 10, viewport.y - 2),
            palette.background
        );
        assert_eq!(
            at(&app, &mut bytes, viewport.x + 10, viewport.bottom() + 2),
            palette.background
        );
        let first = bytes;
        app.scroll_by(10);
        assert_ne!(painted(&app), first, "later lines replace earlier lines");
    }

    fn at(app: &App, bytes: &mut [u8], x: i32, y: i32) -> u32 {
        Canvas::new(bytes, app.width, app.height, 1).pixel(x, y)
    }

    fn inked(app: &App, bytes: &mut [u8], area: Rect, colour: u32) -> bool {
        let canvas = Canvas::new(bytes, app.width, app.height, 1);
        (area.y..area.bottom())
            .any(|y| (area.x..area.right()).any(|x| canvas.pixel(x, y) == colour))
    }

    fn row_rect(app: &App, id: &str) -> Rect {
        app.layout()
            .into_iter()
            .find(|(index, _)| app.view.rows[*index].id == id)
            .map(|(_, rect)| rect)
            .expect("the row is shown")
    }

    fn ink_rows(app: &App, bytes: &mut [u8], rect: Rect, colour: u32) -> Option<(i32, i32)> {
        let canvas = Canvas::new(bytes, app.width, app.height, 1);
        let rows: Vec<_> = (rect.y..rect.bottom())
            .filter(|&y| (rect.x..rect.right()).any(|x| canvas.pixel(x, y) == colour))
            .collect();
        Some((*rows.first()?, *rows.last()?))
    }

    /// Verifies group headings are larger and set lower in taller rows with a rule below across all
    /// shipped themes.
    /// Both text and rule must use readable `forms`-family heading and muted colour pairs on the
    /// form ground.
    #[test]
    fn a_group_heading_is_drawn_above_a_sections_heading_in_every_theme() {
        let before = seeddesk_ui::appearance::current();
        for snapshot in seeddesk_app_widgets::own_colours::themes() {
            seeddesk_ui::appearance::adopt(snapshot);
            let name = seeddesk_ui::appearance::theme::with(|theme| theme.name.clone());
            assert!(
                theme::group_heading_pixels() >= theme::heading_pixels() + 2.0,
                "{name}: a group heading's words are clearly larger"
            );
            assert!(
                theme::group_heading_row_extra() > theme::heading_row_extra(),
                "{name}: a group heading has more room"
            );
            let app = app(vec![
                Row::group_heading("group", "Hello"),
                Row::heading("section", "Hello"),
            ]);
            let palette = (app.current_style().palette)();
            let group = row_rect(&app, "group");
            let section = row_rect(&app, "section");
            let mut bytes = painted(&app);
            let words = |rect: Rect| {
                Rect::new(
                    rect.x,
                    rect.y,
                    rect.width,
                    super::group_heading_inset() + theme::group_heading_line_height(),
                )
                .intersect(rect)
            };
            let (group_top, group_bottom) =
                ink_rows(&app, &mut bytes, words(group), palette.heading)
                    .unwrap_or_else(|| panic!("{name}: the group heading is written"));
            let (section_top, section_bottom) =
                ink_rows(&app, &mut bytes, words(section), palette.heading)
                    .unwrap_or_else(|| panic!("{name}: the section heading is written"));
            assert!(
                group_bottom - group_top > section_bottom - section_top,
                "{name}: the group's words are taller"
            );
            assert!(
                group_top - group.y > section_top - section.y,
                "{name}: the group heading leaves more room above its words"
            );
            let rule = super::group_rule(group, 1, theme::row_padding());
            assert!(rule.y > group_bottom && rule.bottom() <= group.bottom());
            assert_eq!(
                at(&app, &mut bytes, rule.centre_x(), rule.y),
                palette.muted,
                "{name}: a rule closes the group heading off"
            );
        }
        seeddesk_ui::appearance::adopt(before);
    }

    #[test]
    fn a_button_row_is_the_windows_button_with_its_words_wrapped_from_the_left() {
        let mut app = app(vec![Row::button("network", SENTENCE, true)]);
        let palette = (app.current_style().palette)();
        let rect = row_rect(&app, "network");
        let row = app.view.rows[0].clone();
        assert_eq!(
            rect.width,
            app.content_width(),
            "long words fill the column"
        );
        let lines = app.label_height(&row) / theme::line_height();
        assert!(lines >= 2, "the label wraps in a form this narrow");
        assert_eq!(
            label_layout(&app, &app.view.rows[0], rect).lines(
                &app.text,
                SENTENCE,
                rect.width,
                &button_style(&palette, false)
            ),
            app.wrapped(SENTENCE, rect.width - 2 * theme::row_padding()),
            "the button writes the lines the form measured its row by"
        );

        let mut bytes = painted(&app);
        let style = button_style(&palette, false);
        assert_eq!(
            at(&app, &mut bytes, rect.right() - 3, rect.bottom() - 3),
            style.palette.face(ButtonState::Idle),
            "the face is the window's button's"
        );
        let ButtonEdge::Outlined { colour, .. } = style.edge else {
            panic!("the window's button is outlined");
        };
        assert_eq!(at(&app, &mut bytes, rect.x, rect.centre_y()), colour);
        for line in 0..lines {
            let words = Rect::new(
                rect.x + theme::row_padding(),
                rect.y + theme::button_label_inset() + line * theme::line_height(),
                rect.width / 3,
                theme::line_height(),
            );
            assert!(
                inked(&app, &mut bytes, words, style.label),
                "line {line} is written from the row's left"
            );
        }

        app.focus = Some("network".to_owned());
        let mut bytes = painted(&app);
        let ButtonEdge::Outlined { colour: focus, .. } = button_style(&palette, true).edge else {
            panic!("the window's button is outlined");
        };
        assert_ne!(focus, colour);
        assert_eq!(
            at(&app, &mut bytes, rect.x, rect.centre_y()),
            focus,
            "a row the keyboard is on wears the shared focus colour"
        );
    }

    #[test]
    fn an_option_has_no_face_until_the_pointer_is_on_it() {
        let mut app = app(vec![
            Row::choice("metric", "Metric", true, true),
            Row::choice("imperial", "Imperial", false, true),
        ]);
        let palette = (app.current_style().palette)();
        let chosen = row_rect(&app, "metric");
        let other = row_rect(&app, "imperial");
        let bare = (other.right() - 4, other.bottom() - 4);
        let mut bytes = painted(&app);
        assert_eq!(
            at(&app, &mut bytes, bare.0, bare.1),
            palette.background,
            "an option at rest is the form behind it"
        );
        let ring = Rect::new(
            chosen.x + theme::row_padding(),
            chosen.y,
            theme::radio_size(),
            chosen.height,
        );
        assert!(inked(&app, &mut bytes, ring, palette.chosen));
        assert!(
            inked(
                &app,
                &mut bytes,
                Rect::new(
                    chosen.x + theme::row_padding() + theme::choice_inset(),
                    chosen.y,
                    chosen.width / 3,
                    chosen.height
                ),
                button_style(&palette, false).label
            ),
            "its words stand after its ring"
        );

        app.pointer_moved(f64::from(bare.0), f64::from(bare.1));
        let mut bytes = painted(&app);
        assert_eq!(
            at(&app, &mut bytes, bare.0, bare.1),
            hover_tint_argb(palette.background),
            "under the pointer it wears the shared hover tint"
        );
    }

    /// Boolean settings draw a square ticked box (never a radio ring), and dependent settings align
    /// their box under the parent setting's label.
    #[test]
    fn an_on_off_setting_is_a_ticked_box_and_what_depends_on_it_stands_in() {
        let app = app(vec![
            Row::check("slow", "Count a key only once it has been held", true, true),
            Row::choice("slow-300", "Held for 300 ms", true, true)
                .in_group("delay")
                .indented(),
            Row::check("mouse", "Move the pointer with the keypad", false, true),
        ]);
        let palette = (app.current_style().palette)();
        let parent = row_rect(&app, "slow");
        let child = row_rect(&app, "slow-300");
        let off = row_rect(&app, "mouse");
        assert_eq!(
            child.x,
            parent.x + theme::choice_inset(),
            "a dependent row stands one step in, its mark under its parent's words"
        );
        assert_eq!(
            child.right(),
            parent.right(),
            "and ends where its parent does"
        );
        assert_eq!(off.x, parent.x);

        let mut bytes = painted(&app);
        let ticked = super::mark_in(parent, theme::row_padding());
        let style = CheckBoxStyle::standard();
        assert_eq!(ticked.width, theme::radio_size());
        assert!(
            inked(&app, &mut bytes, ticked, style.ticked_face),
            "a box that is on is filled"
        );
        assert!(
            inked(&app, &mut bytes, ticked, style.tick),
            "and carries a tick"
        );
        let unticked = super::mark_in(off, theme::row_padding());
        let edge = at(&app, &mut bytes, unticked.x, unticked.centre_y());
        assert_eq!(edge, style.edge, "a box that is off wears the field's edge");
        assert_eq!(
            at(&app, &mut bytes, unticked.x + 2, unticked.y + 2),
            style.face,
            "and its face reaches into its corners: a box, not a ring"
        );
        let ring = super::mark_in(child, theme::row_padding());
        assert!(
            inked(&app, &mut bytes, ring, palette.chosen),
            "the dependent choice keeps its ring"
        );
        assert_eq!(
            at(&app, &mut bytes, ring.x + 1, ring.y + 1),
            palette.background,
            "whose corners are the form behind it"
        );
    }

    #[test]
    fn a_field_row_is_the_windows_field_box() {
        let mut app = app(vec![Row::field("zone", "Time zone", "Europe/Berlin")]);
        let palette = (app.current_style().palette)();
        let rect = row_rect(&app, "zone");
        let row = app.view.rows[0].clone();
        assert!(matches!(row.kind, RowKind::Field(_)));
        let field = Rect::new(
            rect.x,
            rect.y + app.label_height(&row) + theme::field_gap(),
            rect.width,
            theme::field_height(),
        );
        let mut bytes = painted(&app);
        assert_eq!(
            at(&app, &mut bytes, field.right() - 3, field.bottom() - 3),
            palette.field.face
        );
        assert_eq!(
            at(&app, &mut bytes, field.x, field.centre_y()),
            palette.field.edge
        );
        assert!(inked(
            &app,
            &mut bytes,
            field.inset_xy(theme::row_padding(), 0),
            palette.field.ink
        ));

        app.focus = Some("zone".to_owned());
        let mut bytes = painted(&app);
        assert_eq!(
            at(&app, &mut bytes, field.x, field.centre_y()),
            palette.field.focused_edge,
            "a field with the keys wears the edge that says so"
        );
    }

    /// A warning row draws a framed notice band carrying a warning sign and
    /// bold words, reports the `warning` inspection role, and meets WCAG 2 AA
    /// contrast floors in every shipped theme with high contrast off and on.
    #[test]
    fn a_warning_row_draws_a_notice_band_warning_sign_and_bold_words_readable_in_every_theme() {
        use seeddesk_app_widgets::own_colours::{shortfalls_under, themes};
        use seeddesk_ui::appearance::{presented_argb, Ink};

        for high_contrast in [false, true] {
            let snapshots = themes().into_iter().map(|mut snapshot| {
                snapshot.preferences.high_contrast = high_contrast;
                snapshot
            });
            let found = shortfalls_under(snapshots, |reads| {
                let palette = (Style::window().palette)();
                let background = presented_argb(palette.background, Ink::Fill);
                let notice = presented_argb(palette.notice, Ink::Fill);
                let notice_text = presented_argb(palette.notice_text, Ink::Text);
                let sign = presented_argb(palette.warning_edge, Ink::Text);
                let border = presented_argb(palette.warning_edge, Ink::Edge);
                reads.text("warning text on notice band", notice_text, notice);
                reads.mark("warning sign on notice band", sign, notice);
                reads.mark("warning border on form background", border, background);
                reads.mark("warning border on notice band", border, notice);
            });
            assert!(
                found.is_empty(),
                "high_contrast={high_contrast}:\n{}",
                found.join("\n")
            );
        }

        let before = seeddesk_ui::appearance::current();
        for high_contrast in [false, true] {
            for mut snapshot in themes() {
                snapshot.preferences.high_contrast = high_contrast;
                seeddesk_ui::appearance::adopt(snapshot);
                let name = seeddesk_ui::appearance::theme::with(|theme| theme.name.clone());
                let form = app(vec![Row::warning("warn", SENTENCE)]);
                let rect = row_rect(&form, "warn");
                let palette = (form.current_style().palette)();
                let mut bytes = painted(&form);
                let notice = presented_argb(palette.notice, Ink::Fill);
                let border = presented_argb(palette.warning_edge, Ink::Edge);
                let sign_ink = presented_argb(palette.warning_edge, Ink::Text);
                let text_ink = presented_argb(palette.notice_text, Ink::Text);
                assert_eq!(
                    at(&form, &mut bytes, rect.x, rect.centre_y()),
                    border,
                    "{name} (hc={high_contrast}): warning row carries a visible border"
                );
                assert_eq!(
                    at(&form, &mut bytes, rect.right() - 4, rect.bottom() - 4),
                    notice,
                    "{name} (hc={high_contrast}): warning row uses the notice fill"
                );
                let sign = super::warning_sign_in(rect, theme::row_padding());
                assert!(
                    inked(&form, &mut bytes, sign, sign_ink),
                    "{name} (hc={high_contrast}): warning sign is drawn before the text"
                );
                let words_box = Rect::new(
                    rect.x + theme::row_padding() + theme::choice_inset(),
                    rect.y + theme::button_row_extra() / 2,
                    rect.width - theme::row_padding() * 2 - theme::choice_inset(),
                    theme::line_height(),
                );
                assert!(
                    inked(&form, &mut bytes, words_box, text_ink),
                    "{name} (hc={high_contrast}): bold warning text is drawn on the notice band"
                );
                let inspected = crate::inspect::payload(
                    &form,
                    f64::from(rect.centre_x()),
                    f64::from(rect.centre_y()),
                )
                .expect("warning row is inspectable");
                assert_eq!(
                    inspected.nodes.last().map(|node| node.role),
                    Some("warning"),
                    "{name}: warning row exposes the warning accessibility role"
                );
            }
        }
        seeddesk_ui::appearance::adopt(before);
    }
}
