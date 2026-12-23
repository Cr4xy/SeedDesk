//! Every box comes from `crate::chooser::layout` (shared with pointer hit-testing and Point at...);
//! painting only picks colors and draws text.

use seeddesk_ui::ButtonState;

use crate::canvas::Canvas;
use crate::choice::{self, SegmentedStyle};
use crate::chooser::layout::Layout;
use crate::chooser::{Chooser, Target};
use crate::combobox;
use crate::geom::Rect;
use crate::paint::{self, Look};
use crate::text::Align;
use crate::theme;
use crate::widget::WidgetSource;
use crate::widget_source;

pub const PANEL_DRAW: WidgetSource = widget_source!(Draw);

/// Caller paints its own window first, then calls this; the scrim dims rather than replaces what is
/// behind so the question stays visually tied to it.
pub fn frame(canvas: &mut Canvas, chooser: &Chooser) {
    panel(canvas, chooser);
    in_front(canvas, chooser);
}

/// What stands over the panel: the open list of filters, or a question. A
/// host adding its own rows to the panel paints them before this.
pub fn in_front(canvas: &mut Canvas, chooser: &Chooser) {
    let layout = chooser.layout();
    if let Some(list) = &layout.filter_options {
        combobox::options(
            canvas,
            &chooser.browser.text,
            list,
            |index| {
                let filter = chooser.filters().get(index)?;
                Some(filter.label.as_str())
            },
            chooser.filter_list.highlighted(),
            chooser.active_filter(),
        );
    }
    replacement(canvas, chooser, layout);
}

/// Everything of [`frame`] that nothing else stands behind.
pub fn panel(canvas: &mut Canvas, chooser: &Chooser) {
    let layout = chooser.layout();
    if chooser.fills_the_window() {
        // The question's bands above and below the browser are bars of File
        // Explorer's own window, drawn as its toolbar is.
        canvas.fill(layout.panel, theme::role_chrome());
        if !layout.browser.is_empty() {
            let browser = layout.browser;
            canvas.fill(
                Rect::new(browser.x, browser.y - 1, browser.width, 1),
                theme::role_divider(),
            );
            canvas.fill(
                Rect::new(browser.x, browser.bottom(), browser.width, 1),
                theme::role_divider(),
            );
        }
    } else {
        canvas.fill_blended(layout.scrim, theme::role_scrim(), theme::role_scrim_alpha());
        // What the panel dims is behind it: a press there selects nothing.
        canvas.cover(layout.scrim);
        canvas.fill_outlined(
            layout.panel,
            theme::role_dialog_radius(),
            1,
            theme::role_dialog_edge(),
            theme::role_dialog(),
        );
    }

    let text = &chooser.browser.text;
    text.heading().draw_in(
        canvas,
        layout.title,
        Align::Left,
        &title_of(chooser),
        theme::heading_text_size(),
        theme::role_text_strong(),
    );

    sources(canvas, chooser, layout);
    if chooser.showing_place().is_some() {
        canvas.clipped(layout.body, |canvas| items(canvas, chooser, layout));
    } else if !layout.browser.is_empty() {
        canvas.clipped(layout.browser, |canvas| {
            paint::frame(canvas, &chooser.browser);
        });
    }
    name(canvas, chooser, layout);
    answer(canvas, chooser, layout);
    footer(canvas, chooser, layout);
}

/// Every waiting mark [`frame`] turns: the browser's, and the one on the
/// answer while the question is being answered.
pub fn spinners(chooser: &Chooser) -> Vec<Rect> {
    let layout = chooser.layout();
    let mut marks = Vec::new();
    if chooser.showing_place().is_none() && !layout.browser.is_empty() {
        marks = paint::spinners(&chooser.browser);
        for mark in &mut marks {
            *mark = mark.intersect(layout.browser);
        }
    }
    if chooser.confirm_busy() {
        marks.push(confirm_spinner(layout.confirm));
    }
    marks.retain(|mark| !mark.is_empty());
    marks
}

/// How much of the verb's button its waiting mark takes.
pub(super) fn waiting_side() -> i32 {
    seeddesk_ui::appearance::metric(12)
}

/// Where the verb stands beside the mark.
pub(super) fn confirm_words(confirm: Rect) -> Rect {
    Rect::new(
        confirm.x,
        confirm.y,
        (confirm_spinner(confirm).x - confirm.x).max(0),
        confirm.height,
    )
}

fn confirm_spinner(confirm: Rect) -> Rect {
    let side = waiting_side();
    Rect::new(
        confirm.right() - side - theme::role_gap() / 2,
        confirm.centre_y() - side / 2,
        side,
        side,
    )
}

/// The heading, which states the one kind of file when there is only one to
/// state rather than offering a choice nobody can make differently.
pub(super) fn title_of(chooser: &Chooser) -> String {
    let purpose = chooser.heading();
    match chooser.filters() {
        [only] if !only.offers_everything() => crate::localization::format_with_detail(
            "chooser.title.filter",
            &[("purpose", purpose), ("filter", &only.label)],
            "Files",
            &format!("{purpose}\n{}", only.label),
        ),
        _ => purpose.to_owned(),
    }
}

pub const SOURCES_DRAW: WidgetSource = widget_source!(Draw);

fn sources(canvas: &mut Canvas, chooser: &Chooser, layout: &Layout) {
    if layout.sources.is_empty() {
        return;
    }
    let text = &chooser.browser.text;
    let hovered = chooser.hovered();
    let pressed = chooser.press.armed().copied();
    let showing = chooser.showing_place();
    for (index, rect) in layout.sources.iter().enumerate() {
        let target = Chooser::source_target(index);
        let chosen = showing == index.checked_sub(1);
        paint::button(
            canvas,
            text,
            *rect,
            &chooser.source_label(index),
            if chosen { Look::Primary } else { Look::Plain },
            true,
            hovered == Some(target),
            pressed == Some(target),
        );
    }
}

pub const ITEMS_DRAW: WidgetSource = widget_source!(Draw);

fn items(canvas: &mut Canvas, chooser: &Chooser, layout: &Layout) {
    if let Some(state) = chooser.place_state() {
        let text = &chooser.browser.text;
        if let Some(status) = &state.status {
            text.draw_in(
                canvas,
                layout.place_status,
                Align::Left,
                status,
                theme::small_text_size(),
                theme::role_text_muted(),
            );
        }
        let hovered = chooser.hovered();
        let pressed = chooser.press.armed().copied();
        if !layout.place_retry.is_empty() {
            crate::controls::button(
                canvas,
                text,
                layout.place_retry,
                crate::localization::text("Retry"),
                &crate::controls::ButtonStyle::standard(Look::Plain).focused(chooser.retry_focused),
                ButtonState::from_pointer(
                    chooser.retry_enabled(),
                    hovered == Some(Target::PlaceRetry),
                    pressed == Some(Target::PlaceRetry),
                ),
            );
        }
        if !layout.place_copy.is_empty() {
            paint::button(
                canvas,
                text,
                layout.place_copy,
                crate::localization::text("Copy"),
                Look::Plain,
                chooser.place_copy_enabled(),
                hovered == Some(Target::PlaceCopy),
                pressed == Some(Target::PlaceCopy),
            );
        }
    }
    layout.place_bar.paint(
        canvas,
        chooser.place_scroll.look(
            crate::scrollbar::Look::standard(),
            chooser.hovered() == Some(Target::PlaceScrollbar),
        ),
    );
    let text = &chooser.browser.text;
    if layout.items.is_empty() {
        let place = chooser
            .showing_place()
            .and_then(|index| chooser.places().get(index));
        if let Some(place) = place {
            text.draw_in(
                canvas,
                layout.when_empty,
                Align::Centre,
                &place.when_empty,
                theme::text_size(),
                theme::role_text_muted(),
            );
        }
        return;
    }
    let hovered = chooser.hovered();
    for (rect, index) in &layout.items {
        let _control = canvas.control_area(*rect);
        let Some(item) = chooser.items().get(*index) else {
            continue;
        };
        let selected = chooser.selected_item() == Some(*index);
        let face = if selected {
            Some(theme::row_selected())
        } else if hovered == Some(Target::Item(*index)) {
            Some(theme::role_row_hovered())
        } else if index % 2 == 1 {
            Some(theme::role_row_alternate())
        } else {
            None
        };
        if let Some(face) = face {
            canvas.fill(*rect, face);
        }
        let inner = rect.inset_xy(theme::role_padding(), 0);
        let available = chooser.item_available(*index);
        let colour = if available {
            theme::role_text()
        } else {
            theme::role_text_muted()
        };
        let row_label = chooser.item_label(*index).expect("laid-out place item");
        let (label, rest) = inner.split_left(if item.detail.is_empty() {
            inner.width
        } else {
            inner.width * 2 / 3
        });
        let (_, detail) = rest.split_left(theme::role_gap());
        text.draw_in(
            canvas,
            label,
            Align::Left,
            &row_label,
            theme::text_size(),
            colour,
        );
        text.draw_in(
            canvas,
            detail,
            Align::Right,
            &item.detail,
            theme::small_text_size(),
            theme::role_text_muted(),
        );
    }
}

pub const NAME_DRAW: WidgetSource = widget_source!(Draw);

fn name(canvas: &mut Canvas, chooser: &Chooser, layout: &Layout) {
    if layout.name.is_empty() {
        return;
    }
    let text = &chooser.browser.text;
    text.draw_in(
        canvas,
        layout.name_label,
        Align::Left,
        crate::localization::text("Name"),
        theme::text_size(),
        theme::role_text_muted(),
    );
    crate::controls::field_box(
        canvas,
        text,
        layout.name,
        crate::controls::field_text_area(layout.name),
        &chooser.name,
        chooser.name_has_keys(),
        "",
    );
}

pub const ANSWER_DRAW: WidgetSource = widget_source!(Draw);

/// The line a panel choosing a folder states its answer on: the folder's own
/// name first, because a long path is shortened from its end, and then where
/// that folder is.
fn answer(canvas: &mut Canvas, chooser: &Chooser, layout: &Layout) {
    if layout.answer.is_empty() {
        return;
    }
    let Some((folder, within)) = chooser.answering_folder_words() else {
        return;
    };
    let text = &chooser.browser.text;
    text.draw_in(
        canvas,
        layout.answer_label,
        Align::Left,
        crate::localization::text("Folder"),
        theme::text_size(),
        theme::role_text_muted(),
    );
    let named = text.draw_in(
        canvas,
        layout.answer,
        Align::Left,
        &folder,
        theme::text_size(),
        theme::role_text_strong(),
    );
    let Some(within) = within else {
        return;
    };
    let (_, rest) = layout
        .answer
        .split_left((named.right() - layout.answer.x + theme::role_gap()).min(layout.answer.width));
    text.draw_in(
        canvas,
        rest,
        Align::Left,
        &within,
        theme::text_size(),
        theme::role_text_muted(),
    );
}

pub const FOOTER_DRAW: WidgetSource = widget_source!(Draw);

fn footer(canvas: &mut Canvas, chooser: &Chooser, layout: &Layout) {
    let text = &chooser.browser.text;
    let hovered = chooser.hovered();
    let pressed = chooser.press.armed().copied();

    if let (Some(first), Some(last)) = (layout.filters.first(), layout.filters.last()) {
        let labels: Vec<&str> = chooser
            .filters()
            .iter()
            .map(|filter| filter.label.as_str())
            .collect();
        choice::segmented_in(
            canvas,
            text,
            first.union(*last),
            &layout.filters,
            &labels,
            Some(chooser.active_filter()),
            |index| {
                ButtonState::from_pointer(
                    true,
                    hovered == Some(Target::Filter(index)),
                    pressed == Some(Target::Filter(index)),
                )
            },
            &SegmentedStyle::standard(),
        );
    }

    if !layout.filter_box.is_empty() {
        combobox::field(
            canvas,
            text,
            layout.filter_box,
            chooser
                .filters()
                .get(chooser.active_filter())
                .map_or("", |filter| filter.label.as_str()),
            combobox::Look {
                enabled: true,
                hovered: hovered == Some(Target::FilterBox),
                pressed: pressed == Some(Target::FilterBox),
                open: layout.filter_options.is_some(),
                focused: chooser.filter_has_keys(),
            },
            &crate::controls::FieldStyle::standard(),
        );
    }

    paint::button(
        canvas,
        text,
        layout.cancel,
        crate::localization::text("Cancel"),
        Look::Plain,
        true,
        hovered == Some(Target::Cancel),
        pressed == Some(Target::Cancel),
    );
    // The verb is only offered when there is something for it to act on, so
    // pressing it is never the way to find out that nothing was chosen.
    if !chooser.confirm_busy() {
        paint::button(
            canvas,
            text,
            layout.confirm,
            chooser.verb(),
            Look::Primary,
            chooser.confirm_enabled(),
            hovered == Some(Target::Confirm),
            pressed == Some(Target::Confirm),
        );
        return;
    }
    let style = crate::controls::ButtonStyle::standard(Look::Primary);
    crate::controls::marked_button(
        canvas,
        layout.confirm,
        &style,
        ButtonState::Disabled,
        |canvas, _, ink| {
            text.draw_in(
                canvas,
                confirm_words(layout.confirm),
                Align::Centre,
                chooser.verb(),
                style.label_size,
                ink,
            );
        },
    );
    canvas.spinner(
        confirm_spinner(layout.confirm),
        2,
        chooser.browser.spinner_phase(),
        theme::role_text_muted(),
    );
}

pub const REPLACEMENT_DRAW: WidgetSource = widget_source!(Draw);

fn replacement(canvas: &mut Canvas, chooser: &Chooser, layout: &Layout) {
    let Some(question) = &layout.replacement else {
        return;
    };
    let hovered = chooser.hovered();
    let pressed = chooser.press.armed().copied();
    chooser.with_replacement_spec(|spec| {
        crate::dialog::paint(
            canvas,
            &chooser.browser.text,
            &question.frame,
            spec,
            &crate::dialog::DialogStyle::standard(),
            |index| {
                let target = Some(if index == 0 {
                    Target::Cancel
                } else {
                    Target::Confirm
                });
                seeddesk_ui::ButtonState::from_pointer(true, hovered == target, pressed == target)
            },
        );
    });
}
