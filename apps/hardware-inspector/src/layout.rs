//! Single source of truth for window geometry: painting, pointer hit-testing, and Point at... all
//! call frame() so drawn bounds and hit targets cannot diverge.

use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::controls::{ButtonStyle, Look};
use seeddesk_app_widgets::find_bar;
use seeddesk_app_widgets::menu::{self, Anchor, Item, MenuStyle, Row};
use seeddesk_app_widgets::scroll_view::Extent;
use seeddesk_app_widgets::scrollbar::Scrollbar;
use seeddesk_app_widgets::split_pane::{Split, SplitStyle};
use seeddesk_app_widgets::status_line;

use crate::app::{App, CopyChoice};
use crate::geom::Rect;
use crate::theme;
use seeddesk_app_drawing::widget::WidgetSource;

pub const FRAME_DEFINITION: WidgetSource = widget_source!(Definition);
pub const READING_DEFINITION: WidgetSource = widget_source!(Definition);
pub const THUMB_DEFINITION: WidgetSource = widget_source!(Definition);
pub const SIDEBAR_SPLIT: WidgetSource = widget_source!(Definition);
pub const JUMP_DEFINITION: WidgetSource = widget_source!(Definition);

/// Uses an on-the-edge split taking zero width and drawing no idle line because the sidebar's
/// sunken border already marks the boundary.
#[must_use]
pub fn split_style() -> SplitStyle {
    SplitStyle::standard().on_the_edge()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    pub commands: Rect,
    pub window: Rect,
    pub toolbar: Rect,
    pub title: Rect,
    pub search: find_bar::SearchBox,
    pub gaps: Rect,
    pub refresh: Rect,
    pub copy: Rect,
    pub split: Split,
    pub sidebar: Rect,
    pub sidebar_list: Rect,
    /// Nothing at all when the column fits: an empty track holds no point, so
    /// nothing can be taken hold of that is not there.
    pub sidebar_bar: Scrollbar,
    pub sidebar_extent: Extent,
    pub detail: Rect,
    pub detail_list: Rect,
    pub detail_bar: Scrollbar,
    pub detail_extent: Extent,
    pub status: Rect,
}

pub fn frame(app: &App) -> Frame {
    let window = Rect::new(0, 0, app.width, app.height);
    let (toolbar, rest) = window.split_top(theme::toolbar_height());
    let (body, status) = rest.split_bottom(status_line::Style::standard().height);
    let split = app.sidebar_split.layout(body, 1, &split_style());
    let (sidebar, detail) = (split.first, split.second);

    // The toolbar reads right to left: the controls take the room they need and
    // the page's name has whatever is left, because a name shortens gracefully
    // and a button does not.
    let inside = toolbar.inset_xy(
        theme::role_padding(),
        (theme::toolbar_height() - theme::button_height()) / 2,
    );
    let table = app.command_table();
    let command_width = table.toolbar_width(&app.text, false).min(inside.width);
    let (rest, commands) = inside.split_right(command_width);
    let (rest, _) = rest.split_right(theme::role_gap());
    let search_width = theme::field_width().min((rest.width - theme::role_gap()).max(0));
    let (title, search_area) = rest.split_right(search_width);
    let search = Rect::new(
        search_area.x,
        search_area.y + (search_area.height - theme::field_height()) / 2,
        search_area.width,
        theme::field_height().min(search_area.height),
    );
    let search = find_bar::lay_out_box(search, !app.search.is_empty());
    let bar = table.toolbar(commands, &app.text);
    let button = |action| {
        bar.buttons
            .iter()
            .find(|(id, _)| *id == action)
            .map_or(Rect::EMPTY, |(_, area)| *area)
    };
    let gaps = button(4);
    let refresh = button(2);
    let copy = button(7);

    let sidebar_inner = sidebar.inset(theme::bevel_depth());
    let sidebar_scrolls = app.sidebar_height() > sidebar_inner.height;
    let (sidebar_list, sidebar_scrollbar) = if sidebar_scrolls {
        sidebar_inner.split_right(theme::role_scrollbar_width().min(sidebar_inner.width))
    } else {
        (sidebar_inner, Rect::EMPTY)
    };
    let sidebar_extent = Extent::pixels(app.sidebar_height(), sidebar_list.height);
    // Insets only the visual thumb rather than the track so pointer hit-testing keeps the full
    // track width instead of shrinking to a 6px target.
    let sidebar_bar = app
        .sidebar_scroll
        .bar(sidebar_scrollbar, sidebar_extent)
        .inset(theme::scroll_thumb_inset());

    let detail_inner = detail.inset_xy(theme::role_padding(), theme::role_gap());
    // Wrapping and the reading targets keep the same width when a later
    // report first needs its scrollbar.
    let (detail_list, detail_scrollbar) =
        detail_inner.split_right(theme::role_scrollbar_width().min(detail_inner.width));
    let detail_extent = Extent::pixels(app.content_height, detail_list.height);
    let detail_bar = app
        .detail_scroll
        .bar(detail_scrollbar, detail_extent)
        .inset(theme::scroll_thumb_inset());

    Frame {
        commands,
        window,
        toolbar,
        title,
        search,
        gaps,
        refresh,
        copy,
        split,
        sidebar,
        sidebar_list,
        sidebar_bar,
        sidebar_extent,
        detail,
        detail_list,
        detail_bar,
        detail_extent,
        status,
    }
}

pub const COPY_MENU_DEFINITION: WidgetSource = widget_source!(Definition);

pub struct CopyMenu {
    pub rows: Vec<Row<CopyChoice>>,
    pub placed: menu::Placed,
}

pub fn copy_menu_style() -> MenuStyle {
    MenuStyle::standard()
}

pub fn copy_menu(app: &App) -> Option<CopyMenu> {
    let open = app.copy_menu.as_ref()?;
    let rows: Vec<_> = open
        .choices()
        .into_iter()
        .map(|choice| {
            let detail = open.detail(choice);
            let item = Item::new(choice, open.label(choice));
            Row::Item(if detail.is_empty() {
                item
            } else {
                item.detail(detail)
            })
        })
        .collect();
    let placed = menu::layout(
        &rows,
        Anchor::Point(open.anchor.0, open.anchor.1),
        Rect::new(0, 0, app.width, app.height),
        &app.text,
        &copy_menu_style(),
    );
    Some(CopyMenu { rows, placed })
}

#[cfg(test)]
pub fn category_row(frame: &Frame, app: &App, index: usize) -> Rect {
    let _ = frame;
    app.tree_layout()
        .rows
        .iter()
        .find(|r| r.id == (index, None))
        .map_or(Rect::EMPTY, |r| r.area)
}

pub fn line_row(frame: &Frame, app: &App, index: usize) -> Rect {
    let Some(placed) = app.lines.get(index) else {
        return Rect::EMPTY;
    };
    Rect::new(
        frame.detail_list.x,
        frame.detail_list.y + placed.top - app.detail_scroll.pixels(),
        frame.detail_list.width,
        placed.height,
    )
}

/// Splits a group heading bar between its title and optional right-hand note. When there is no
/// note, the title uses the full width; when a note exists, it takes only the room it needs (up to
/// 40% of the bar) so long titles are not unnecessarily clipped.
pub fn heading(row: Rect, text: &crate::text::Text, note: Option<&str>) -> (Rect, Rect) {
    let inside = row.inset_xy(theme::cell_inset(), 0);
    let Some(note_text) = note else {
        return (inside, Rect::EMPTY);
    };
    let gap = theme::cell_inset();
    let max_note = (inside.width * 2 / 5).max(0);
    let measured = text.measure(note_text, theme::small_text_size());
    let note_width = measured.min(max_note).min((inside.width - gap).max(0));
    let (left, note_area) = inside.split_right(note_width);
    let (title_area, _) = left.split_right(gap.min(left.width));
    (title_area, note_area)
}

/// Splits a reading into label and value columns; clamps the 1/3 label share between LABEL_MINIMUM
/// and LABEL_MAXIMUM so narrow windows do not crush labels and wide windows avoid huge gaps.
pub fn reading(row: Rect) -> (Rect, Rect) {
    let inside = row.inset_xy(theme::cell_inset(), 0);
    let label_width = ((f64::from(inside.width) * theme::LABEL_SHARE) as i32)
        .clamp(theme::LABEL_MINIMUM, theme::LABEL_MAXIMUM)
        .min(inside.width);
    let (label, value) = inside.split_left(label_width);
    (label, value.inset_xy(theme::cell_inset(), 0))
}

/// Splits a reading row into label, value, and optional trailing "Open" button for rows that link
/// to another section. Unlinked rows keep the exact geometry of [`reading`].
pub fn reading_parts(row: Rect, text: &crate::text::Text, linked: bool) -> (Rect, Rect, Rect) {
    let (label, value) = reading(row);
    if !linked {
        return (label, value, Rect::EMPTY);
    }
    let style = ButtonStyle::standard(Look::Plain);
    let open_label = crate::locale::text("Open");
    let gap = theme::role_gap();
    let max_width = (value.width / 2).max(0);
    let button_width = (text.measure(open_label, style.label_size) + 20)
        .max(56)
        .min(max_width);
    if button_width <= 0 || value.width <= button_width + gap {
        return (label, value, Rect::EMPTY);
    }
    let (rest, action_slot) = value.split_right(button_width);
    let (value_area, _) = rest.split_right(gap.min(rest.width));
    let height = (theme::row_height() - 4).clamp(16, row.height.max(0));
    let button = Rect::new(
        action_slot.x,
        row.y + (theme::row_height() - height) / 2,
        action_slot.width,
        height,
    );
    (label, value_area, button)
}

/// Empty-search view: message line, optional hint, and wrapped jump chips for other sections that
/// hold matches under the active search and gap filter.
pub struct EmptySearch {
    pub message: Rect,
    pub hint: Rect,
    pub jumps: Vec<(usize, String, Rect)>,
}

pub fn empty_search(frame: &Frame, app: &App) -> EmptySearch {
    let area = frame
        .detail_list
        .inset_xy(theme::role_padding(), theme::role_padding());
    let line_h = theme::row_height();
    let gap = theme::role_gap();
    let style = ButtonStyle::standard(Look::Plain);
    let button_h = theme::button_height();

    let matching: Vec<(usize, String)> = if app.needle().is_empty() {
        Vec::new()
    } else {
        app.report
            .categories
            .iter()
            .enumerate()
            .filter_map(|(index, category)| {
                let count = app.category_matches.get(index).copied().unwrap_or(0);
                (index != app.selected && count > 0).then(|| {
                    (
                        index,
                        format!(
                            "{} ({})",
                            category.display_title(),
                            crate::format::thousands(count as u64)
                        ),
                    )
                })
            })
            .collect()
    };

    if matching.is_empty() {
        return EmptySearch {
            message: frame.detail_list,
            hint: Rect::EMPTY,
            jumps: Vec::new(),
        };
    }

    // Wrap chips to estimate total block height so the whole block sits cleanly centered.
    let mut rows: Vec<Vec<(usize, String, i32)>> = vec![Vec::new()];
    let mut row_w = 0;
    for (index, label) in matching {
        let width = (app.text.measure(&label, style.label_size) + 24)
            .max(72)
            .min(area.width.max(1));
        let needed = if rows.last().is_some_and(|r| r.is_empty()) {
            width
        } else {
            row_w + gap + width
        };
        if !rows.last().is_some_and(|r| r.is_empty()) && needed > area.width {
            rows.push(Vec::new());
            row_w = 0;
        }
        if !rows.last().is_some_and(|r| r.is_empty()) {
            row_w += gap;
        }
        row_w += width;
        rows.last_mut().unwrap().push((index, label, width));
    }

    let chips_h = rows.len() as i32 * button_h + (rows.len().saturating_sub(1) as i32) * gap;
    let total_h = line_h + gap + line_h + gap * 2 + chips_h;
    let start_y = area.y + ((area.height - total_h) / 2).max(0);
    let message = Rect::new(area.x, start_y, area.width, line_h);
    let hint = Rect::new(area.x, message.bottom() + gap, area.width, line_h);

    let mut jumps = Vec::new();
    let mut y = hint.bottom() + gap * 2;
    for row in rows {
        if y + button_h > frame.detail_list.bottom() {
            break;
        }
        let width_sum: i32 = row.iter().map(|(_, _, w)| *w).sum::<i32>()
            + (row.len().saturating_sub(1) as i32) * gap;
        let mut x = area.x + ((area.width - width_sum) / 2).max(0);
        for (index, label, width) in row {
            jumps.push((index, label, Rect::new(x, y, width, button_h)));
            x += width + gap;
        }
        y += button_h + gap;
    }

    EmptySearch {
        message,
        hint,
        jumps,
    }
}

pub fn wrap_value(text: &crate::text::Text, value: &str, width: i32) -> Vec<String> {
    seeddesk_app_drawing::text::wrap(text, value, width, theme::text_size())
        .into_iter()
        .flat_map(|line| {
            // The inspection label is bounded per node. Every visible line
            // is small enough to reach its tail through that same contract.
            let chars: Vec<_> = line.chars().collect();
            if chars.is_empty() {
                vec![String::new()]
            } else {
                chars
                    .chunks(seeddesk_app_drawing::widget::MAX_LABEL_CHARS)
                    .map(|chunk| chunk.iter().collect())
                    .collect()
            }
        })
        .collect()
}

pub fn value_rows<'a>(frame: &Frame, app: &'a App, index: usize) -> Vec<(Rect, &'a str)> {
    let placed = &app.lines[index];
    let crate::app::Line::Reading { group, row, .. } = placed.line else {
        return Vec::new();
    };
    let linked = app
        .report
        .categories
        .get(app.selected)
        .and_then(|c| c.groups.get(group))
        .and_then(|g| g.rows.get(row))
        .is_some_and(|r| r.target.is_some());
    let (_, value, _) = reading_parts(line_row(frame, app, index), &app.text, linked);
    app.value_lines
        .get(&(group, row))
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(line, text)| {
            (
                Rect::new(
                    value.x,
                    value.y + line as i32 * theme::row_height(),
                    value.width,
                    theme::row_height(),
                ),
                text.as_str(),
            )
        })
        .collect()
}

#[cfg(test)]
/// Where the search box draws its caret at `now`, or nothing while the box
/// lacks the keys or the caret is blinked off.
pub fn caret(frame: &Frame, app: &App, now: std::time::Instant) -> Rect {
    seeddesk_app_widgets::field_input::Drawing::new(
        &seeddesk_app_widgets::text_field_view!(
            app.search.field(),
            &app.text,
            frame.search.text,
            theme::text_size()
        ),
        app.search.focused(),
        now,
    )
    .caret
    .map_or(Rect::EMPTY, |r| Rect::new(r.x, r.y, r.width, r.height))
}

#[cfg(test)]
mod tests {
    use super::{caret, category_row, frame, line_row, reading};
    use crate::app::tests::app;
    use crate::geom::Rect;
    use crate::theme;
    use seeddesk_app_widgets::scroll_view::ScrollView;

    #[test]
    fn long_values_keep_every_character_and_reflow_with_their_available_width() {
        let (mut app, _scratch) = app("layout-long-values");
        let original = "é界0123456789".repeat(100);
        app.report.categories[0].groups[0].rows[0].value = original.clone();
        for width in [theme::MINIMUM_WIDTH as i32, 1040, 2400] {
            app.resized(width, theme::MINIMUM_HEIGHT as i32);
            app.rebuild();
            let wrapped = &app.value_lines[&(0, 0)];
            assert_eq!(wrapped.concat(), original);
            assert!(wrapped.len() > 1);
            let available = super::reading(frame(&app).detail_list).1.width;
            for line in wrapped {
                assert!(line.chars().count() <= seeddesk_app_drawing::widget::MAX_LABEL_CHARS);
                assert!(app.text.measure(line, theme::text_size()) <= available);
            }
            let index = app
                .lines
                .iter()
                .position(|placed| {
                    matches!(
                        placed.line,
                        crate::app::Line::Reading {
                            group: 0,
                            row: 0,
                            ..
                        }
                    )
                })
                .unwrap();
            assert_eq!(
                app.lines[index].height,
                wrapped.len() as i32 * theme::row_height()
            );
            assert_eq!(
                super::value_rows(&frame(&app), &app, index).len(),
                wrapped.len()
            );
        }
        app.report.categories[0].groups[0].rows[0].value = "short".into();
        app.rebuild();
        assert_eq!(app.value_lines[&(0, 0)], ["short"]);
    }

    #[test]
    fn the_window_is_divided_without_any_pixel_being_used_twice() {
        let (app, _scratch) = app("layout-frame");
        let frame = frame(&app);
        assert_eq!(frame.window, Rect::new(0, 0, app.width, app.height));
        assert_eq!(frame.toolbar.y, 0);
        assert_eq!(frame.sidebar.y, frame.toolbar.bottom());
        assert_eq!(frame.detail.x, frame.sidebar.right());
        assert_eq!(frame.status.bottom(), app.height);
        assert_eq!(frame.sidebar.bottom(), frame.status.y);
        assert!(frame.detail_list.right() <= frame.window.right());
        assert!(
            frame.title.right() <= frame.search.area.x,
            "the page's name must not run under the search box"
        );
        assert!(frame.search.area.right() <= frame.gaps.x);
        assert!(frame.gaps.right() <= frame.refresh.x);
        assert!(frame.refresh.right() <= app.width);
    }

    #[test]
    fn the_sidebar_is_as_wide_as_the_divider_on_its_edge_says() {
        let (mut app, _scratch) = app("layout-divider");
        let before = frame(&app);
        assert!(
            before.split.divider.is_empty(),
            "it takes no room of its own"
        );
        let grip = before.split.grip;
        let (x, y) = (f64::from(grip.centre_x()), f64::from(grip.centre_y()));
        assert!(app.sidebar_split.press(&before.split, x, y, 0).taken);
        assert!(app.sidebar_split.motion(&before.split, x + 40.0, y).taken);
        assert!(app.sidebar_split.release().taken);
        let after = frame(&app);
        assert_eq!(after.sidebar.width, before.sidebar.width + 40);
        assert_eq!(after.detail.x, after.sidebar.right());
        assert_eq!(after.detail.right(), app.width);

        let x = f64::from(after.split.grip.centre_x());
        app.sidebar_split.press(&after.split, x, y, 1000);
        app.sidebar_split.motion(&after.split, 5000.0, y);
        app.sidebar_split.release();
        assert_eq!(
            frame(&app).detail.width,
            theme::sidebar_sizes().other_least,
            "the readings keep their least"
        );

        app.sidebar_split.take_keys();
        let split = frame(&app).split;
        assert!(app.sidebar_split.key(&split, crate::app::Key::Home, false));
        assert_eq!(
            frame(&app).sidebar.width,
            theme::sidebar_sizes().least,
            "Home takes it as far as it goes"
        );
    }

    #[test]
    fn the_sidebar_rows_stack_and_follow_the_scroll() {
        let (mut app, _scratch) = app("layout-sidebar");
        let frame = frame(&app);
        let first = category_row(&frame, &app, 0);
        let second = category_row(&frame, &app, 1);
        assert_eq!(first.y, frame.sidebar_list.y);
        assert_eq!(second.y, first.bottom());
        assert_eq!(first.height, theme::category_height());
        app.sidebar_scroll = ScrollView::at(10);
        let scrolled = category_row(&super::frame(&app), &app, 0);
        assert_eq!(scrolled.y, frame.sidebar_list.y - 10);
    }

    #[test]
    fn the_page_lines_stack_and_follow_the_scroll() {
        let (mut app, _scratch) = app("layout-lines");
        app.select_id("processor");
        let frame = frame(&app);
        let first = line_row(&frame, &app, 0);
        let second = line_row(&frame, &app, 1);
        assert_eq!(first.y, frame.detail_list.y);
        assert_eq!(second.y, first.bottom());
        assert_eq!(line_row(&frame, &app, app.lines.len()), Rect::EMPTY);
        app.detail_scroll = ScrollView::at(25);
        assert_eq!(
            line_row(&super::frame(&app), &app, 0).y,
            frame.detail_list.y - 25
        );
    }

    #[test]
    fn a_heading_uses_the_whole_width_when_there_is_no_note() {
        let (app, _scratch) = app("layout-heading");
        let row = Rect::new(0, 0, 600, theme::group_header_height());
        let (title, note) = super::heading(row, &app.text, None);
        assert_eq!(title, row.inset_xy(theme::cell_inset(), 0));
        assert!(note.is_empty());

        let (title_noted, note_area) = super::heading(row, &app.text, Some("card0"));
        assert!(!note_area.is_empty());
        assert!(title_noted.right() < note_area.x);
        assert!(
            title_noted.width > row.width * 2 / 3,
            "a short note leaves more than two thirds for the title"
        );
    }

    #[test]
    fn a_reading_is_two_halves_that_never_overlap() {
        let row = Rect::new(0, 0, 600, theme::row_height());
        let (label, value) = reading(row);
        assert!(label.right() <= value.x);
        assert!(value.right() <= row.right());
        assert!(label.width >= theme::LABEL_MINIMUM);

        let narrow = Rect::new(0, 0, 200, theme::row_height());
        let (label, value) = reading(narrow);
        assert_eq!(
            label.width,
            theme::LABEL_MINIMUM,
            "a narrow window keeps the labels readable"
        );
        assert!(value.width >= 0);

        let wide = Rect::new(0, 0, 3000, theme::row_height());
        let (label, _) = reading(wide);
        assert_eq!(
            label.width,
            theme::LABEL_MAXIMUM,
            "a wide window does not leave a field of blank between the two"
        );
    }

    #[test]
    fn the_caret_is_only_there_when_the_search_box_has_the_keys() {
        let (mut app, _scratch) = app("layout-caret");
        // A moment the blink shows the caret, however long setting the app
        // up took: the caret blinks off on the wall clock.
        let shown = app
            .search
            .field()
            .caret_shown_at()
            .unwrap_or_else(std::time::Instant::now);
        assert_eq!(caret(&frame(&app), &app, shown), Rect::EMPTY);
        app.search.set_focused(true);
        let layout = frame(&app);
        let caret = caret(&layout, &app, shown);
        assert!(!caret.is_empty());
        assert_eq!(
            caret.x, layout.search.text.x,
            "an empty box, an empty caret"
        );
    }
}
