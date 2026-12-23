//! Single layout source of truth for the chooser panel: painting, hit testing, and Point-at
//! inspection all consume the same computed rectangles so drawn, clickable, and inspected controls
//! never diverge.

use crate::choice::SegmentedStyle;
use crate::chooser::{footer_height, name_height, title_height, Chooser, Target};
use crate::combobox;
use crate::geom::Rect;
use crate::theme;
use crate::widget::WidgetSource;
use crate::widget_source;

fn sources_height() -> i32 {
    seeddesk_ui::appearance::metric(30)
}
/// How wide one filter's button is, at most.
fn filter_width() -> i32 {
    seeddesk_ui::appearance::metric(150)
}
/// The most filters that stand beside each other as buttons. More of them are
/// a list, as are fewer whose names would not be readable.
const FILTER_BUTTONS: usize = 3;
/// How much of a longer name a filter's button shows at least.
fn readable_filter_width() -> i32 {
    seeddesk_ui::appearance::metric(96)
}
/// How wide the closed list of filters is, at most.
fn filter_box_width() -> i32 {
    seeddesk_ui::appearance::metric(280)
}
fn button_width() -> i32 {
    seeddesk_ui::appearance::metric(88)
}
/// The column of the word in front of a field: as wide as the word is in the
/// person's language and text size, and never more than half the row.
fn word_width(text: &crate::text::Text, word: &str, row: i32) -> i32 {
    (text.measure(word, theme::text_size()) + theme::role_gap())
        .max(seeddesk_ui::appearance::metric(56))
        .min(row / 2)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    /// The app's own window, all of which is dimmed behind the panel.
    pub window: Rect,
    pub scrim: Rect,
    pub panel: Rect,
    pub title: Rect,
    /// One button per source: the filesystem first, then the app's own places.
    /// Empty when the app supplied no places, because one source needs no
    /// choosing between.
    pub sources: Vec<Rect>,
    /// Where the shared browser stands. Empty while a supplied place shows.
    pub browser: Rect,
    /// The viewport in which browser content and attached question rows scroll.
    pub body: Rect,
    /// The list of a supplied place, when one is showing: the row and which
    /// item it draws.
    pub items: Vec<(Rect, usize)>,
    pub place_area: Rect,
    pub place_status: Rect,
    pub place_retry: Rect,
    pub place_copy: Rect,
    pub place_extent: crate::scroll_view::Extent,
    pub place_bar: crate::scrollbar::Scrollbar,
    pub when_empty: Rect,
    /// The word in front of the name field, and the field. Both empty when the
    /// panel is not saving.
    pub name_label: Rect,
    pub name: Rect,
    /// The word in front of the folder the verb would answer with, and that
    /// folder. Both empty unless the panel is choosing a folder.
    pub answer_label: Rect,
    pub answer: Rect,
    /// One button per filter offered. Empty when only one is, and when they
    /// are a list instead.
    pub filters: Vec<Rect>,
    /// The closed list of filters, showing the chosen one. Empty when they
    /// are buttons.
    pub filter_box: Rect,
    /// That list while it is open, over everything but a question.
    pub filter_options: Option<combobox::List>,
    pub cancel: Rect,
    pub confirm: Rect,
    /// The modal question standing over the chooser before an existing file is
    /// replaced or a broad folder is shared. Its presence makes every chooser
    /// control behind it inert.
    pub replacement: Option<Replacement>,
}

/// The small, modal question standing over the chooser panel, with the safe
/// answer first and the confirming answer second.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Replacement {
    pub frame: crate::dialog::Placed,
    /// Dead zone on the confirm button overlapping the panel's verb to prevent accidental
    /// double-click confirmation (empty for overwrites).
    pub avoid_confirm: Rect,
}

impl Replacement {
    #[must_use]
    pub fn cancel(&self) -> Rect {
        self.frame.buttons.first().copied().unwrap_or(Rect::EMPTY)
    }

    #[must_use]
    pub fn confirm(&self) -> Rect {
        self.frame.buttons.get(1).copied().unwrap_or(Rect::EMPTY)
    }
}

impl Layout {
    pub const HIT_TEST: WidgetSource = widget_source!(HitTest);

    /// Hit-tests (x, y) inside the window; checks the scrim last so controls drawn above it match
    /// before background dismissal.
    #[must_use]
    pub fn target(&self, x: f64, y: f64) -> Option<Target> {
        if !self.window.holds(x, y) {
            return None;
        }
        // Modal question blocks all hits behind it so file rows cannot change the pending
        // destination, and avoid_confirm prevents the verb's rectangle from hitting the confirm
        // button.
        if let Some(replacement) = &self.replacement {
            return match replacement.frame.button_at(x, y) {
                Some(0) => Some(Target::Cancel),
                Some(_) if replacement.avoid_confirm.holds(x, y) => None,
                Some(_) => Some(Target::Confirm),
                None => None,
            };
        }
        if let Some(list) = self.filter_options.filter(|list| list.frame.holds(x, y)) {
            return Some(
                list.option_at(x, y)
                    .map_or(Target::FilterList, Target::FilterOption),
            );
        }
        for (index, rect) in self.sources.iter().enumerate() {
            if rect.holds(x, y) {
                return Some(Chooser::source_target(index));
            }
        }
        if self.body.holds(x, y) {
            if !self.place_bar.thumb.is_empty() && self.place_bar.track.holds(x, y) {
                return Some(Target::PlaceScrollbar);
            }
            if self.place_retry.holds(x, y) {
                return Some(Target::PlaceRetry);
            }
            if self.place_copy.holds(x, y) {
                return Some(Target::PlaceCopy);
            }
            for (rect, index) in &self.items {
                if rect.holds(x, y) {
                    return Some(Target::Item(*index));
                }
            }
        }
        for (index, rect) in self.filters.iter().enumerate() {
            if rect.holds(x, y) {
                return Some(Target::Filter(index));
            }
        }
        if self.filter_box.holds(x, y) {
            return Some(Target::FilterBox);
        }
        if self.name.holds(x, y) {
            return Some(Target::NameField);
        }
        if self.confirm.holds(x, y) {
            return Some(Target::Confirm);
        }
        if self.cancel.holds(x, y) {
            return Some(Target::Cancel);
        }
        if self.browser.holds(x, y) {
            return Some(Target::Browser);
        }
        // Anywhere else on the panel is the panel, which does nothing. Only
        // what is outside it dismisses.
        if self.panel.holds(x, y) {
            return None;
        }
        Some(Target::Scrim)
    }
}

pub const PANEL_DEFINITION: WidgetSource = widget_source!(Definition);

/// Computes panel geometry and updates chooser.browser's box in place so chooser and browser
/// layouts stay synchronized.
pub fn compute(chooser: &mut Chooser, window: Rect) -> Layout {
    compute_body(chooser, window, None)
}

/// The same fixed controls, with the browser in a host-owned scrollable body.
pub fn compute_scrolling_body(
    chooser: &mut Chooser,
    window: Rect,
    browser_height: i32,
    offset: i32,
    gutter: i32,
) -> Layout {
    compute_body(chooser, window, Some((browser_height, offset, gutter)))
}

/// The browser's own bands plus one real row, from the same metrics as its layout.
pub fn minimum_browser_height(chooser: &Chooser) -> i32 {
    theme::toolbar_height()
        + crate::layout::tabs_height(&chooser.browser)
        + theme::status_height()
        + crate::layout::style(chooser.browser.view).header_height
        + chooser.browser.view.row_height()
}

fn compute_body(chooser: &mut Chooser, window: Rect, scrolling: Option<(i32, i32, i32)>) -> Layout {
    // A window that is itself the question has no app behind it: the panel is
    // the whole of it and there is no margin to dim or to dismiss it by.
    let fills = chooser.fills_the_window();
    let panel = if fills {
        window
    } else {
        super::panel_in(window)
    };
    let mut layout = Layout {
        window,
        scrim: if fills { Rect::default() } else { window },
        panel,
        ..Layout::default()
    };
    let inner = panel.inset(theme::role_padding());
    let (title, rest) = inner.split_top(title_height());
    layout.title = title;

    let mut rest = rest;
    if !chooser.places().is_empty() {
        let (sources, below) = rest.split_top(sources_height());
        layout.sources = source_buttons(sources, chooser.places().len() + 1);
        let (_, below) = below.split_top(theme::role_gap() / 2);
        rest = below;
    }

    let (rest, footer) = rest.split_bottom(footer_height());
    footer_row(chooser, footer, &mut layout);

    let rest = if chooser.purpose().names_a_file() {
        let (above, name) = rest.split_bottom(name_height());
        let row = name.inset_xy(0, ((name.height - theme::field_height()) / 2).max(0));
        let (label, field) = row.split_left(word_width(
            &chooser.browser.text,
            crate::localization::text("Name"),
            row.width,
        ));
        layout.name_label = label;
        layout.name = field;
        above
    } else if chooser.purpose().names_a_folder() {
        // The same strip a Save panel names its file in says which folder
        // this one is about to answer with, so the verb is never a guess
        // between the folder being shown and a row highlighted inside it.
        let (above, answer) = rest.split_bottom(name_height());
        let row = answer.inset_xy(0, 4);
        let (label, folder) = row.split_left(word_width(
            &chooser.browser.text,
            crate::localization::text("Folder"),
            row.width,
        ));
        layout.answer_label = label;
        layout.answer = folder;
        above
    } else {
        rest
    };

    let body = if fills {
        Rect::new(panel.x, rest.y, panel.width, rest.height)
    } else {
        rest
    };
    let (viewport, _) = body.split_right(scrolling.map_or(0, |(_, _, gutter)| gutter));
    layout.body = viewport;
    let rest = scrolling.map_or(rest, |(height, offset, _)| {
        Rect::new(viewport.x, viewport.y - offset, viewport.width, height)
    });
    if chooser.showing_place().is_some() {
        layout.place_area = rest.intersect(viewport);
        let mut rows = rest;
        if let Some(state) = chooser.place_state().filter(|state| state.reserved) {
            let (status, below) = rows.split_top(seeddesk_ui::appearance::metric(30));
            rows = below;
            let (words, retry) = if state.retry {
                status.split_right(label_width(chooser, crate::localization::text("Retry")))
            } else {
                (status, Rect::EMPTY)
            };
            let (words, copy) = if state.status.is_some() {
                words.split_right(label_width(chooser, crate::localization::text("Copy")))
            } else {
                (words, Rect::EMPTY)
            };
            layout.place_status = words.intersect(viewport);
            layout.place_retry = retry.intersect(viewport);
            layout.place_copy = copy.intersect(viewport);
        }
        list_of_items(chooser, rows, &mut layout);
        if scrolling.is_some() {
            layout
                .items
                .retain(|(row, _)| row.intersect(viewport) == *row);
            layout.when_empty = layout.when_empty.intersect(viewport);
            layout.place_bar = chooser.place_scroll.bar(
                layout.place_bar.track.intersect(viewport),
                layout.place_extent,
            );
        }
    } else {
        // In a dedicated non-scrolling chooser window, the browser spans edge-to-edge (panel width)
        // like File Explorer's own window rather than inside the panel's margin.
        let browser = if fills && scrolling.is_none() {
            Rect::new(panel.x, rest.y, panel.width, rest.height)
        } else {
            rest
        };
        layout.browser = browser.intersect(viewport);
        chooser.browser.placed_in(browser);
    }
    if layout.filter_box.is_empty() {
        chooser.filter_focused = false;
    }
    if layout.filter_box.is_empty() || chooser.question_stands() || chooser.browser_in_front() {
        chooser.filter_list.close();
    }
    layout.filter_options = filter_options(chooser, &layout);
    if chooser.question_stands() {
        let avoid_confirm = if chooser.confirming_folder_share() {
            layout.confirm
        } else {
            Rect::EMPTY
        };
        layout.replacement = Some(replacement_question(chooser, panel, avoid_confirm));
    }
    layout
}

pub const REPLACEMENT_DEFINITION: WidgetSource = widget_source!(Definition);

fn replacement_question(
    chooser: &Chooser,
    chooser_panel: Rect,
    avoid_confirm: Rect,
) -> Replacement {
    Replacement {
        frame: chooser.with_replacement_spec_in(chooser_panel, |spec| {
            crate::dialog::layout(
                chooser_panel,
                &chooser.browser.text,
                spec,
                &crate::dialog::DialogStyle::standard(),
            )
        }),
        avoid_confirm,
    }
}

fn label_width(chooser: &Chooser, label: &str) -> i32 {
    chooser.browser.text.measure(label, theme::text_size()) + seeddesk_ui::appearance::metric(24)
}

fn source_buttons(area: Rect, count: usize) -> Vec<Rect> {
    let count = i32::try_from(count).unwrap_or(1).max(1);
    let width = area.width / count;
    (0..count)
        .map(|index| Rect::new(area.x + index * width, area.y, width - 2, area.height))
        .collect()
}

pub const ITEMS_DEFINITION: WidgetSource = widget_source!(Definition);

/// The list one supplied place is shown as, which is the same row height the
/// browser's own list uses so the two do not read as two different lists.
fn list_of_items(chooser: &mut Chooser, area: Rect, layout: &mut Layout) {
    let count = chooser.items().len();
    let row_height = (theme::preview_row_height() / 2).max(1);
    let capacity = usize::try_from(area.height / row_height).unwrap_or(0);
    let extent = crate::scroll_view::Extent::new(count, capacity);
    let old = chooser.laid_out.place_extent;
    let was_visible = chooser
        .selected_item
        .is_some_and(|index| chooser.place_scroll.shows(index, 1, old));
    chooser.place_scroll.clamp(extent);
    if capacity > 0 && (chooser.place_reveal || (old != extent && was_visible)) {
        if let Some(index) = chooser.selected_item {
            chooser.place_scroll.reveal(index, 1, extent);
            chooser.place_reveal = false;
        }
    }
    layout.place_extent = extent;
    // Reserve the gutter even for a short list, so its rows never shift.
    let (rows, track) = area.split_right(seeddesk_ui::appearance::metric(12));
    layout.place_bar = chooser.place_scroll.bar(track, extent);
    if count == 0 {
        layout.when_empty = rows;
        return;
    }
    let mut rest = rows;
    let first = chooser.place_scroll.within(extent);
    for index in first..first.saturating_add(capacity).min(count) {
        let (row, below) = rest.split_top(row_height);
        layout.items.push((row, index));
        rest = below;
    }
}

pub const FOOTER_DEFINITION: WidgetSource = widget_source!(Definition);

fn footer_row(chooser: &Chooser, area: Rect, layout: &mut Layout) {
    let inner = area.inset_xy(0, ((area.height - theme::button_height()) / 2).max(0));
    // Room for the waiting mark is kept from the start, so that answering
    // moves nothing.
    let (rest, confirm) = inner.split_right(
        button_width().max(label_width(chooser, chooser.verb()) + super::paint::waiting_side()),
    );
    let (rest, _) = rest.split_right(theme::role_gap());
    let (rest, cancel) = rest
        .split_right(button_width().max(label_width(chooser, crate::localization::text("Cancel"))));
    let (rest, _) = rest.split_right(theme::role_gap());
    layout.confirm = confirm;
    layout.cancel = cancel;

    // One kind of file is not a choice, so it is stated in the panel's title
    // rather than offered as a button nobody can press differently.
    if chooser.filters().len() < 2 {
        return;
    }
    let widest = widest_filter(chooser);
    let count = i32::try_from(chooser.filters().len()).unwrap_or(1).max(1);
    let width = (rest.width / count).min(filter_width());
    let readable =
        (widest + SegmentedStyle::standard().label_inset * 2).min(readable_filter_width());
    if chooser.filters().len() > FILTER_BUTTONS || width < readable {
        // The arrow stands in a square at the field's end.
        let wanted = widest + rest.height + theme::role_padding() * 2;
        let (filter_box, _) = rest.split_left(
            wanted
                .clamp(filter_width(), filter_box_width())
                .min(rest.width),
        );
        layout.filter_box = filter_box;
        return;
    }
    layout.filters = (0..count)
        .map(|index| Rect::new(rest.x + index * width, rest.y, width, rest.height))
        .collect();
}

fn widest_filter(chooser: &Chooser) -> i32 {
    chooser
        .filters()
        .iter()
        .map(|filter| {
            chooser
                .browser
                .text
                .measure(&filter.label, theme::text_size())
        })
        .max()
        .unwrap_or(0)
}

/// Where the open list of filters stands: as wide as its longest name needs,
/// inside the panel.
pub(super) fn filter_options(chooser: &Chooser, layout: &Layout) -> Option<combobox::List> {
    if !chooser.filter_list.is_open() || layout.filter_box.is_empty() {
        return None;
    }
    let field = layout.filter_box;
    // The check mark stands in a square at the row's end.
    let wanted = widest_filter(chooser) + field.height + theme::role_padding() * 3;
    Some(chooser.filter_list.list(
        field.into(),
        chooser.filters().len(),
        &combobox::list_style(wanted.max(field.width)),
        layout.panel.into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::{word_width, Layout, Rect, Target};

    #[test]
    fn a_word_in_front_of_a_field_gets_the_room_it_needs() {
        let text = crate::text::Text::new().unwrap();
        for word in ["Name", "Dateiname", "Nom du fichier"] {
            let needed = text.measure(word, crate::theme::text_size());
            assert!(word_width(&text, word, 600) > needed, "{word}");
        }
        assert_eq!(
            word_width(&text, "Name", 600),
            seeddesk_ui::appearance::metric(56),
            "a short word leaves the field where it always began"
        );
        assert_eq!(word_width(&text, &"long ".repeat(40), 600), 300);
    }

    #[test]
    fn scrolled_place_controls_only_accept_input_where_the_body_is_painted() {
        let window = Rect::new(0, 0, 300, 300);
        let body = Rect::new(20, 100, 260, 100);
        let above = Rect::new(220, 80, 60, 30);
        let below = Rect::new(220, 190, 60, 30);
        let layout = Layout {
            window,
            panel: window,
            body,
            place_retry: above,
            place_copy: below,
            items: vec![(Rect::new(20, 60, 100, 30), 0)],
            ..Layout::default()
        };
        assert_eq!(layout.target(230.0, 85.0), None);
        assert_eq!(layout.target(230.0, 105.0), Some(Target::PlaceRetry));
        assert_eq!(layout.target(230.0, 195.0), Some(Target::PlaceCopy));
        assert_eq!(layout.target(230.0, 215.0), None);
        assert_eq!(layout.target(25.0, 70.0), None);
    }
}
