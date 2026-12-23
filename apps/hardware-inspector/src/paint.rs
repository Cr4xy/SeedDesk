//! Geometry comes solely from crate::layout (shared with pointer hit-testing and "Point at..."),
//! keeping this module purely visual.
//! Each WidgetSource const identifies where a painted element originated in diagnostics.

use seeddesk_app_drawing::looks;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::controls::{self, ButtonStyle, FieldStyle, Look};
use seeddesk_app_widgets::find_bar;
use seeddesk_app_widgets::progress::{self, ProgressStyle};
use seeddesk_app_widgets::scrollbar::Look as ScrollbarLook;
use seeddesk_app_widgets::status_line::{self, StatusLine, Words};
use seeddesk_ui::appearance::skin;

use crate::app::{App, Control, CopyChoice, Line};
use crate::canvas::Canvas;
use crate::format;
use crate::geom::Rect;
use crate::layout::{self, Frame};
use crate::report::{Group, Row, Tone};
use crate::text::Align;
use crate::theme;
use seeddesk_app_drawing::widget::WidgetSource;

pub const WINDOW_DRAW: WidgetSource = widget_source!(Draw);
pub const TOOLBAR_DRAW: WidgetSource = widget_source!(Draw);
pub const BUTTON_DRAW: WidgetSource = widget_source!(Draw);
pub const SIDEBAR_DRAW: WidgetSource = widget_source!(Draw);
pub const HEADING_DRAW: WidgetSource = widget_source!(Draw);
pub const READING_DRAW: WidgetSource = widget_source!(Draw);
pub const SCROLLBAR_DRAW: WidgetSource = widget_source!(Draw);

fn search_style() -> FieldStyle {
    FieldStyle {
        hint: theme::role_text_absent(),
        sunken: Some(theme::bevel()),
        hint_with_keys: true,
        ..FieldStyle::standard()
    }
}

/// Paints the whole window including command toolbar buttons and overlays. Used by standalone
/// tests, style gallery, and offline drawing workloads that do not run inside `shell`.
#[cfg(test)]
pub fn frame(canvas: &mut Canvas, app: &App) {
    let frame = layout::frame(app);
    window_body(canvas, app, None);
    toolbar_buttons(canvas, app, &frame);
    foreground(canvas, app);
}

/// Paints the window body inside `Application::paint` without duplicating the shell-owned command
/// toolbar buttons or painting overlays beneath that toolbar. When `clip` is `Some`, regions
/// outside the damaged rectangle are skipped.
pub fn window_body(canvas: &mut Canvas, app: &App, clip: Option<Rect>) {
    match clip {
        Some(area) => canvas.fill(area, theme::role_background()),
        None => canvas.clear(theme::role_background()),
    }
    let frame = layout::frame(app);
    let hits = |rect: Rect| clip.is_none_or(|area| !rect.intersect(area).is_empty());
    if hits(frame.toolbar) {
        toolbar(canvas, app, &frame);
    }
    if hits(frame.sidebar) {
        sidebar(canvas, app, &frame);
    }
    if hits(frame.detail) {
        detail(canvas, app, &frame, clip);
    }
    if hits(frame.status) {
        status(canvas, app, &frame);
    }
    // The divider shows only while it is used, over the edge the two columns
    // share, and under the help standing over the window.
    if hits(frame.split.grip) || hits(frame.split.divider) {
        frame
            .split
            .paint(canvas, app.sidebar_split.look(), &layout::split_style());
    }
}

/// Paints app overlays (`copy_menu`, hover `tooltip`) inside `Application::paint_foreground` so
/// they always sit above the shell-drawn command toolbar.
pub fn foreground(canvas: &mut Canvas, app: &App) {
    copy_menu(canvas, app);
    tooltip(canvas, app);
}

pub const COPY_MENU_DRAW: WidgetSource = widget_source!(Draw);

fn copy_menu(canvas: &mut Canvas, app: &App) {
    let (Some(open), Some(menu)) = (&app.copy_menu, layout::copy_menu(app)) else {
        return;
    };
    let row_of = |choice: CopyChoice| {
        menu.rows
            .iter()
            .position(|row| row.action() == Some(choice))
    };
    let lit = match app.hovered() {
        Some(Control::CopyChoice(choice)) => Some(choice),
        _ => open.highlighted,
    }
    .and_then(row_of);
    let pressed = match app.buttons.armed().copied() {
        Some(Control::CopyChoice(choice)) => row_of(choice),
        _ => None,
    };
    seeddesk_app_widgets::menu::paint(
        canvas,
        &app.text,
        &menu.placed,
        &menu.rows,
        lit,
        pressed,
        &layout::copy_menu_style(),
        1.0,
    );
}

fn toolbar(canvas: &mut Canvas, app: &App, frame: &Frame) {
    canvas.fill(frame.toolbar, theme::role_chrome());
    canvas.fill(
        Rect::new(
            frame.toolbar.x,
            frame.toolbar.bottom() - theme::bevel_depth(),
            frame.toolbar.width,
            theme::bevel_depth(),
        ),
        theme::role_divider(),
    );
    let title = app.display_title();
    app.text.draw_in(
        canvas,
        frame.title,
        Align::Left,
        &title,
        theme::title_text_size(),
        theme::role_text_strong(),
    );
    search(canvas, app, frame);
}

#[cfg(test)]
fn toolbar_buttons(canvas: &mut Canvas, app: &App, frame: &Frame) {
    let table = app.command_table();
    let pressed = app.buttons.armed().and_then(|control| match control {
        Control::Gaps => Some(4),
        Control::Refresh => Some(2),
        Control::CopySection => Some(7),
        _ => None,
    });
    table.toolbar(frame.commands, &app.text).paint_pressed(
        canvas,
        &app.text,
        &table,
        app.pointer.map(|(x, y)| (f64::from(x), f64::from(y))),
        pressed,
        false,
    );
}

fn search(canvas: &mut Canvas, app: &App, frame: &Frame) {
    find_bar::paint_box(
        canvas,
        &app.text,
        &frame.search,
        app.search.field(),
        app.search.focused(),
        crate::locale::text("Search every reading"),
        &search_style(),
        app.button_state(Control::ClearSearch),
    );
}

fn sidebar(canvas: &mut Canvas, app: &App, frame: &Frame) {
    let well = looks::bevelled(
        looks::widget().rest(looks::colour(theme::role_panel())),
        theme::bevel(),
    );
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::field(
            canvas,
            theme,
            looks::area(frame.sidebar),
            &well,
            skin::State::REST,
        );
    });
    let tree = app.tree_layout();
    let hover = tree
        .at(
            app.pointer.map_or(-1., |p| f64::from(p.0)),
            app.pointer.map_or(-1., |p| f64::from(p.1)),
        )
        .map(|r| &r.id);
    let query = app.query();
    app.tree.paint_styled(
        canvas,
        &app.text,
        &tree,
        |row| {
            let mut style = app.tree_style();
            if !query.is_empty() {
                let unmatched = match row.node.id {
                    (category, None) => {
                        app.category_matches.get(category).copied().unwrap_or(0) == 0
                    }
                    (category, Some(group)) => app
                        .report
                        .categories
                        .get(category)
                        .and_then(|c| c.groups.get(group))
                        .is_none_or(|g| g.visible_match_count(&query, app.show_gaps) == 0),
                };
                if unmatched {
                    style.text = theme::role_text_absent();
                    style.muted = theme::role_text_absent();
                }
            }
            style
        },
        hover,
        app.focus == crate::app::Focus::Sidebar,
    );
    frame.sidebar_bar.paint(canvas, ScrollbarLook::standard());
}

fn detail(canvas: &mut Canvas, app: &App, frame: &Frame, clip: Option<Rect>) {
    if app.lines.is_empty() {
        let message = if app.report.categories.is_empty() {
            crate::locale::text("This machine published nothing that could be read.")
        } else if app.needle().is_empty() {
            crate::locale::text("There is nothing on this page.")
        } else {
            crate::locale::text("Nothing on this page matches what you typed.")
        };
        let empty = layout::empty_search(frame, app);
        app.text.draw_in(
            canvas,
            empty.message,
            Align::Centre,
            message,
            theme::text_size(),
            theme::role_text_absent(),
        );
        if !empty.jumps.is_empty() {
            app.text.draw_in(
                canvas,
                empty.hint,
                Align::Centre,
                crate::locale::text("Matches in other sections (press Enter for the first):"),
                theme::small_text_size(),
                theme::role_text_muted(),
            );
            let style = ButtonStyle::standard(Look::Plain);
            for (index, label, rect) in empty.jumps {
                controls::button(
                    canvas,
                    &app.text,
                    rect,
                    &label,
                    &style,
                    app.button_state(Control::JumpSection(index)),
                );
            }
        }
        return;
    }
    let Some(category) = app.report.categories.get(app.selected) else {
        return;
    };
    let hovered = app.hovered();
    let visible = clip.map_or(frame.detail_list, |area| frame.detail_list.intersect(area));
    if !visible.is_empty() {
        let scroll_top = app.detail_scroll.pixels() + (visible.y - frame.detail_list.y);
        let first = app
            .lines
            .partition_point(|placed| placed.bottom() <= scroll_top);
        canvas.clipped(frame.detail_list, |canvas| {
            for index in first..app.lines.len() {
                let row = layout::line_row(frame, app, index);
                if row.y >= visible.bottom() {
                    break;
                }
                if row.bottom() <= visible.y {
                    continue;
                }
                match app.lines[index].line {
                    Line::Heading { group } => {
                        if let Some(group) = category.groups.get(group) {
                            heading(canvas, app, row, group);
                        }
                    }
                    Line::Reading {
                        group,
                        row: which,
                        alternate,
                    } => {
                        if let Some(reading) = category
                            .groups
                            .get(group)
                            .and_then(|group| group.rows.get(which))
                        {
                            self::reading(
                                canvas,
                                app,
                                index,
                                row,
                                reading,
                                &app.value_lines[&(group, which)],
                                alternate,
                                matches!(
                                    hovered,
                                    Some(Control::Line(at) | Control::OpenRow(at)) if at == index
                                ),
                            );
                        }
                    }
                    Line::Gap => {}
                }
            }
        });
    }
    if clip.is_none_or(|area| !frame.detail_bar.track.intersect(area).is_empty()) {
        frame.detail_bar.paint(canvas, ScrollbarLook::standard());
    }
}

fn heading(canvas: &mut Canvas, app: &App, row: Rect, group: &Group) {
    let bar = looks::bevelled(
        looks::widget().rest(looks::colour(theme::role_group_header())),
        theme::bevel(),
    );
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::card(canvas, theme, looks::area(row), &bar, skin::State::REST);
    });
    let (title, note) = layout::heading(row, &app.text, group.note.as_deref());
    app.text.draw_in(
        canvas,
        title,
        Align::Left,
        &group.display_title(),
        theme::heading_text_size(),
        theme::role_text_strong(),
    );
    if let Some(text) = &group.note {
        if !note.is_empty() {
            app.text.draw_in(
                canvas,
                note,
                Align::Right,
                text,
                theme::small_text_size(),
                theme::role_text_muted(),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn reading(
    canvas: &mut Canvas,
    app: &App,
    line_index: usize,
    row: Rect,
    reading: &Row,
    wrapped: &[String],
    alternate: bool,
    hovered: bool,
) {
    let face = if hovered {
        theme::role_row_hovered()
    } else if alternate {
        theme::role_row_alternate()
    } else {
        theme::role_group()
    };
    let line = looks::widget().rest(looks::colour(face));
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::card(
            canvas,
            theme,
            looks::area(row),
            &line,
            skin::State::REST.hovered(hovered),
        );
    });
    let (label, value, action) = layout::reading_parts(row, &app.text, reading.target.is_some());
    if let Some(bar) = reading.bar {
        // Drawn behind the value rather than beside it so readings keep one aligned column
        // regardless of whether they have a scale.
        progress::progress_bar(
            canvas,
            value.inset_xy(0, 3),
            bar.fraction,
            &ProgressStyle {
                track: Some(theme::role_bar_track()),
                fill: theme::bar_fill(bar.fraction, bar.scale),
                radius: progress::Corners::Rounded(0),
                inset: 0,
                least: 0,
            },
        );
    }
    app.text.draw_in(
        canvas,
        Rect::new(label.x, label.y, label.width, theme::row_height()),
        Align::Left,
        &reading.display_label(),
        theme::text_size(),
        theme::role_text_muted(),
    );
    for (index, line) in wrapped.iter().enumerate() {
        app.text.draw_in(
            canvas,
            Rect::new(
                value.x,
                value.y + index as i32 * theme::row_height(),
                value.width,
                theme::row_height(),
            ),
            Align::Left,
            line,
            theme::text_size(),
            tone_colour(reading.tone),
        );
    }
    if !action.is_empty() {
        controls::button(
            canvas,
            &app.text,
            action,
            crate::locale::text("Open"),
            &ButtonStyle::standard(Look::Plain),
            app.button_state(Control::OpenRow(line_index)),
        );
    }
}

pub fn tone_colour(tone: Tone) -> u32 {
    match tone {
        Tone::Normal => theme::role_text(),
        Tone::Good => theme::role_text_success(),
        Tone::Bad => theme::role_text_error(),
        Tone::Absent => theme::role_text_absent(),
    }
}

pub const STATUS_DEFINITION: WidgetSource = widget_source!(Definition);

pub fn status_bar(app: &App, frame: &Frame) -> StatusLine {
    let words = if let Some(words) = copy_words(app) {
        words
    } else if app.scan_error.is_some() {
        Words::trouble(app.scan_error_text())
    } else {
        Words::quiet(status_text(app))
    };
    let line = status_line::Line::new(words).detail(Words::faint(hint_text(app)));
    status_line::lay_out(
        &app.text,
        frame.status,
        line,
        &status_line::Style::standard(),
    )
}

/// Status wording for the last Copy; intentionally claims only that the clipboard holds the text,
/// not that anything was pasted or sent.
fn copy_words(app: &App) -> Option<Words> {
    let count = app.copy_feedback?;
    Some(match app.copy_result {
        None => Words::quiet(crate::locale::text("Copying…").to_owned()),
        Some(true) if count == 1 => {
            Words::quiet(crate::locale::text("Copied 1 reading to the clipboard.").to_owned())
        }
        Some(true) => Words::quiet(crate::locale::message(
            "Copied {count} readings to the clipboard.",
            &[("count", &format::thousands(count as u64).to_string())],
        )),
        Some(false) => Words::trouble(
            crate::locale::text(
                "Nothing was copied: the clipboard did not take the text. It still holds what it held before.",
            )
            .to_owned(),
        ),
    })
}

fn status(canvas: &mut Canvas, app: &App, frame: &Frame) {
    status_bar(app, frame).paint(canvas, &app.text);
}

pub fn status_text(app: &App) -> String {
    if app.reading() {
        return if app.report.categories.is_empty() {
            crate::locale::text("Reading hardware information…")
        } else {
            crate::locale::text("Reading again…")
        }
        .to_owned();
    }
    let readings = format::thousands(app.report.rows() as u64);
    let pages = app.report.categories.len();
    if app.needle().is_empty() {
        match app.last_read_text() {
            Some(time) => crate::locale::message(
                "{pages} pages · {readings} readings · Read at {time}",
                &[
                    ("pages", &pages.to_string()),
                    ("readings", &readings),
                    ("time", &time),
                ],
            ),
            None => crate::locale::message(
                "{pages} pages · {readings} readings",
                &[
                    ("pages", &(pages).to_string()),
                    ("readings", &(readings).to_string()),
                ],
            ),
        }
    } else {
        crate::locale::message(
            "{matched} of {readings} readings match “{query}”",
            &[
                (
                    "matched",
                    &(format::thousands(app.total_matches as u64)).to_string(),
                ),
                ("readings", &(readings).to_string()),
                ("query", app.needle()),
            ],
        )
    }
}

pub fn hint_text(app: &App) -> String {
    if app.needle().is_empty() {
        crate::locale::message(
            "Type to search · {command}",
            &[(
                "command",
                &(app.command_table().get(2).unwrap().caption()).to_string(),
            )],
        )
    } else {
        crate::locale::message(
            "{count} shown on this page",
            &[(
                "count",
                &(format::thousands(app.shown() as u64)).to_string(),
            )],
        )
    }
}

/// Hover help is painted last so rows never show through its text.
fn tooltip(canvas: &mut Canvas, app: &App) {
    if let Some(popup) = &app.tooltip.popup {
        popup.paint(canvas, &app.text);
    }
}

#[cfg(test)]
mod tests {
    include!("style_gallery.rs");
    use super::{hint_text, status_text, tone_colour};
    use crate::app::tests::app;
    use crate::app::{App, Control};
    use crate::geom::Rect;
    use crate::layout;
    use crate::report::Tone;
    use crate::scratch::{open_inspector, Painted};
    use crate::theme;
    use seeddesk_app_widgets::scrollbar::Look as ScrollbarLook;
    use seeddesk_app_widgets::theme as shared;
    use seeddesk_ui::{hover_tint_argb, ButtonState};

    fn painted(app: &App) -> (Vec<u8>, i32, i32) {
        let p = Painted::of(app);
        (p.bytes, p.width, p.height)
    }

    #[test]
    fn a_frame_fills_every_region_of_the_window() {
        let (app, _scratch) = app("paint-frame");
        let mut p = Painted::of(&app);
        let frame = layout::frame(&app);
        assert_eq!(
            p.pixel(frame.toolbar.x + 2, frame.toolbar.y + 2),
            theme::role_chrome()
        );
        assert_eq!(
            p.pixel(frame.sidebar.x + 4, frame.sidebar.bottom() - 4),
            theme::role_panel()
        );
        assert_eq!(
            p.pixel(frame.status.x + 2, frame.status.bottom() - 2),
            theme::role_chrome()
        );
    }

    #[test]
    fn the_selected_kind_of_device_is_the_one_wearing_the_selection() {
        let (mut app, _scratch) = app("paint-selected");
        app.select(2);
        let mut p = Painted::of(&app);
        let frame = layout::frame(&app);
        let selected = layout::category_row(&frame, &app, 2);
        assert_eq!(
            p.pixel(selected.x + 4, selected.centre_y()),
            theme::row_selected()
        );
        let other = layout::category_row(&frame, &app, 1);
        assert_eq!(
            p.pixel(other.x + 4, other.centre_y()),
            theme::role_panel(),
            "an unselected row is the sidebar behind it"
        );
    }

    #[test]
    fn opening_a_branch_paints_its_device_groups_and_selected_child() {
        let (mut app, _scratch) = app("paint-device-tree");
        let index = app.report.position("processor").unwrap();
        app.select(index);
        let mut window = open_inspector(app);
        window.press_key(crate::app::Key::Right);
        window.press_key(crate::app::Key::Down);
        let tree = window.app().app.tree_layout();
        let child = tree.rows.iter().find(|r| r.id == (index, Some(0))).unwrap();
        let picture = window.frame();
        assert_eq!(
            picture.at(child.visible.x + 4, child.visible.centre_y()),
            theme::row_selected()
        );
        let mut p = Painted {
            bytes: picture.pixels,
            width: picture.width,
            height: picture.height,
        };
        assert!(p.ink(child.visible.inset_xy(40, 4), theme::row_selected()) > 0);
    }

    #[test]
    fn a_hovered_kind_of_device_answers_the_pointer() {
        let (mut app, _scratch) = app("paint-hover");
        let frame = layout::frame(&app);
        let row = layout::category_row(&frame, &app, 1);
        app.move_to(row.x + 4, row.centre_y());
        let mut p = Painted::of(&app);
        assert_eq!(
            p.pixel(row.x + 4, row.centre_y()),
            theme::role_row_hovered()
        );
    }

    #[test]
    fn a_buttons_face_comes_from_the_shared_palette_and_its_hover_from_the_shared_tint() {
        let (mut app, _scratch) = app("paint-button");
        let frame = layout::frame(&app);
        let mut p = Painted::of(&app);
        assert_eq!(
            p.pixel(frame.refresh.x + 4, frame.refresh.centre_y()),
            shared::role_button_idle()
        );
        assert_eq!(
            p.pixel(frame.refresh.x, frame.refresh.centre_y()),
            shared::role_button_edge(),
            "the toolbar uses the shared button outline"
        );

        app.move_to(frame.refresh.x + 4, frame.refresh.centre_y());
        let mut p = Painted::of(&app);
        assert_eq!(
            p.pixel(frame.refresh.x + 4, frame.refresh.centre_y()),
            hover_tint_argb(shared::role_button_idle()),
            "the hover tint is SeedDesk's, not a colour of this app's own"
        );

        app.press();
        let mut p = Painted::of(&app);
        assert_eq!(
            p.pixel(frame.refresh.x + 4, frame.refresh.centre_y()),
            shared::button_pressed()
        );
        assert_eq!(
            p.pixel(frame.refresh.x, frame.refresh.centre_y()),
            shared::role_button_edge(),
            "the shared outline stays visible while pressed"
        );
        app.release();
    }

    #[test]
    fn a_reading_with_a_scale_is_drawn_with_a_bar_behind_it() {
        let (mut app, _scratch) = app("paint-bar");
        app.select_id("memory");
        let index = app
            .lines
            .iter()
            .position(|placed| match placed.line {
                crate::app::Line::Reading { group, row, .. } => {
                    app.report.categories[app.selected].groups[group].rows[row]
                        .bar
                        .is_some()
                }
                _ => false,
            })
            .expect("a reading with a scale on this machine");
        let frame = layout::frame(&app);
        let row = layout::line_row(&frame, &app, index);
        let (_, value) = layout::reading(row);
        let mut p = Painted::of(&app);
        assert_eq!(
            p.pixel(value.x, value.centre_y()),
            theme::bar_fill(0.5, crate::report::BarScale::Load),
            "half the memory in use is half a bar"
        );
        assert_eq!(
            p.pixel(value.right() - 1, value.centre_y()),
            theme::role_bar_track(),
            "and the other half is the empty track"
        );
    }

    #[test]
    fn a_reading_the_machine_did_not_answer_is_written_in_its_own_colour() {
        assert_eq!(tone_colour(Tone::Normal), theme::role_text());
        assert_eq!(tone_colour(Tone::Good), theme::role_text_success());
        assert_eq!(tone_colour(Tone::Bad), theme::role_text_error());
        assert_eq!(tone_colour(Tone::Absent), theme::role_text_absent());
    }

    #[test]
    fn nothing_the_page_draws_escapes_the_area_it_was_given() {
        let (mut app, _scratch) = app("paint-clip");
        app.select_longest();
        let mut p = Painted::of(&app);
        let frame = layout::frame(&app);
        // The strip between the bottom of the page area and the status bar
        // belongs to neither, and a list that ran over would land in it.
        let below = Rect::new(
            frame.detail.x,
            frame.detail_list.bottom(),
            frame.detail.width,
            (frame.status.y - frame.detail_list.bottom()).max(0),
        );
        if !below.is_empty() {
            assert_eq!(
                p.ink(below, theme::role_background()),
                0,
                "the page drew past the area it was given"
            );
        }
        assert_eq!(p.height, app.height);
    }

    #[test]
    fn the_search_box_shows_what_it_is_for_until_something_is_typed_in_it() {
        let (mut app, _scratch) = app("paint-search");
        let frame = layout::frame(&app);
        let mut p = Painted::of(&app);
        assert!(
            p.ink(frame.search.text, shared::role_field()) > 0,
            "an empty box still says what it is for"
        );
        assert!(
            layout::caret(&frame, &app, std::time::Instant::now()).is_empty(),
            "and shows no caret until it has the keys"
        );

        app.search.set_focused(true);
        app.search_for("disk");
        let mut p = Painted::of(&app);
        let shown = app
            .search
            .field()
            .caret_shown_at()
            .unwrap_or_else(std::time::Instant::now);
        let caret = layout::caret(&frame, &app, shown);
        assert!(!caret.is_empty());
        assert_eq!(
            p.pixel(caret.x, caret.centre_y()),
            seeddesk_app_widgets::theme::role_caret(),
            "the caret is the shared field's"
        );
        assert_eq!(
            p.pixel(frame.search.area.x, frame.search.area.centre_y()),
            shared::field_edge_focused(),
            "a box with the keys wears the edge that says so"
        );
    }

    #[test]
    fn the_clear_cross_is_only_drawn_while_there_is_something_to_clear() {
        let (mut app, _scratch) = app("paint-clear");
        let inside = {
            app.search.insert("nvme");
            let clear = layout::frame(&app).search.clear.expect("a cross");
            app.search.clear();
            clear.inset(2)
        };
        assert_eq!(
            Painted::of(&app).ink(inside, shared::role_field()),
            0,
            "an empty box has nothing to empty"
        );
        app.search_for("nvme");
        assert!(Painted::of(&app).ink(inside, shared::role_field()) > 0);
        assert_eq!(app.button_state(Control::ClearSearch), ButtonState::Idle);
    }

    #[test]
    fn a_page_that_matches_nothing_says_so_rather_than_showing_nothing() {
        let (mut app, _scratch) = app("paint-nomatch");
        app.search_for("nothing on this machine at all");
        assert!(app.lines.is_empty());
        let frame = layout::frame(&app);
        assert!(
            Painted::of(&app).ink(frame.detail_list, theme::role_background()) > 0,
            "an empty page still explains itself"
        );
    }

    #[test]
    fn the_line_along_the_bottom_counts_what_is_there_and_what_matched() {
        let (mut app, _scratch) = app("paint-status");
        let plain = status_text(&app);
        assert!(plain.contains("pages"));
        assert!(plain.contains("readings"));
        assert!(hint_text(&app).contains("F5"));
        app.search_for("nvme");
        let searched = status_text(&app);
        assert!(searched.contains("match"));
        assert!(searched.contains("nvme"));
        assert!(hint_text(&app).contains("shown on this page"));
    }

    #[test]
    fn the_count_and_the_hint_share_the_narrowest_line_without_overlapping() {
        let (mut app, _scratch) = app("paint-status-narrow");
        app.resized(theme::MINIMUM_WIDTH as i32, theme::MINIMUM_HEIGHT as i32);
        app.search_for("a search long enough to need the whole line");
        let frame = layout::frame(&app);
        let line = super::status_bar(&app, &frame);
        assert!(!line.message.is_empty() && !line.detail.is_empty());
        assert!(
            line.message.right() <= line.detail.x,
            "the count {:?} runs into the hint {:?}",
            line.message,
            line.detail
        );
        let mut p = Painted::of(&app);
        assert!(p.holds(line.message, theme::role_text_muted()));
        assert!(p.holds(line.detail, theme::role_text_absent()));
    }

    #[test]
    fn a_scrollbar_is_drawn_only_when_the_list_is_longer_than_its_area() {
        let (mut app, _scratch) = app("paint-scrollbar");
        app.select_longest();
        let frame = layout::frame(&app);
        assert!(!frame.detail_bar.thumb.is_empty());
        let mut p = Painted::of(&app);
        let thumb = frame.detail_bar.thumb;
        assert_eq!(
            p.pixel(thumb.x + thumb.width / 2, thumb.centre_y()),
            ScrollbarLook::standard().thumb,
            "the thumb is the shared scrollbar's"
        );
        let track_colour = ScrollbarLook::standard()
            .track
            .expect("the shared scrollbar has a track");
        assert_eq!(
            p.pixel(
                frame.detail_bar.track.x,
                frame.detail_bar.track.bottom() - 2
            ),
            track_colour,
            "and the track it rides is behind it"
        );
        assert_eq!(
            p.pixel(thumb.x, thumb.y),
            track_colour,
            "the thumb's corner is rounded off the track rather than square"
        );
    }

    #[test]
    fn a_high_resolution_window_draws_the_same_window_at_the_screens_own_scale() {
        let (app, _scratch) = app("paint-scale");
        let mut p = Painted::scaled(&app, 2);
        let layout = layout::frame(&app);
        assert_eq!(
            p.pixel(layout.toolbar.x * 2 + 2, layout.toolbar.y * 2 + 2),
            theme::role_chrome()
        );
        assert_eq!(
            p.pixel(layout.sidebar.x * 2 + 8, layout.sidebar.bottom() * 2 - 8),
            theme::role_panel()
        );
    }

    #[test]
    fn linked_overview_row_and_empty_search_jump_chips_paint_inside_detail_area() {
        let (mut app, _scratch) = app("paint-jumps-and-open");
        app.time_zone = seeddesk_app_services::localtime::TimeZone::utc();
        app.last_read = Some(
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(12 * 3600 + 34 * 60),
        );
        app.select_id("overview");
        let frame = layout::frame(&app);
        let linked_index = app
            .lines
            .iter()
            .position(|placed| match placed.line {
                crate::app::Line::Reading { group, row, .. } => {
                    app.report.categories[0].groups[group].rows[row].target == Some("readiness")
                }
                _ => false,
            })
            .expect("Overview Drivers and firmware row");
        let row = layout::line_row(&frame, &app, linked_index);
        let (label, value, action) = layout::reading_parts(row, &app.text, true);
        assert!(label.right() <= value.x);
        assert!(value.right() <= action.x);
        assert!(action.right() <= row.right());
        let mut overview_png = Painted::of(&app);
        assert!(overview_png.ink(action, theme::role_background()) > 0);

        app.search_for("spectre_v1");
        let empty = layout::empty_search(&frame, &app);
        assert!(!empty.jumps.is_empty());
        for (_, _, rect) in &empty.jumps {
            assert!(rect.x >= frame.detail_list.x && rect.right() <= frame.detail_list.right());
            assert!(rect.y >= empty.hint.bottom());
        }
        let mut jumps_png = Painted::of(&app);
        assert!(jumps_png.ink(empty.jumps[0].2, theme::role_background()) > 0);
    }
}
