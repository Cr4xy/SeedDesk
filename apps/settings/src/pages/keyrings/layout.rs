//! Single layout source shared by `paint`, `Layout::target`, and `inspect` so drawing and
//! hit-testing cannot diverge.
//! `ViewportFlow` searches variable-height rows (keyrings are taller than items) so rendering stays
//! O(visible) even with 2,000 items.

use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::controls::Look;
use seeddesk_app_widgets::dialog;
use seeddesk_app_widgets::scroll_view::Extent;
use seeddesk_app_widgets::scrollbar::Scrollbar;
use seeddesk_app_widgets::split_pane::{Split, SplitStyle};
use seeddesk_app_widgets::status_line::Style;
use seeddesk_ui::ViewportFlow;

use crate::pages::keyrings::app::{Action, App, Focus, Row, Target};
use crate::pages::keyrings::dialog::Dialog;
use crate::pages::keyrings::theme;
use crate::pages::keyrings::widget::WidgetSource;

pub const WINDOW_DEFINITION: WidgetSource = widget_source!(Definition);
pub const HIT_TEST: WidgetSource = widget_source!(HitTest);
pub const COLUMN_SPLIT: WidgetSource = widget_source!(Definition);

/// Inter-panel gap with no separator line of its own; lit only while in use.
#[must_use]
pub fn divider_style() -> SplitStyle {
    SplitStyle {
        thickness: theme::role_padding(),
        line: None,
        ..SplitStyle::standard()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowLayout {
    pub row: Row,
    pub area: Rect,
    pub label: Rect,
    pub state: Rect,
    pub mark: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidebarLayout {
    pub area: Rect,
    pub heading: Rect,
    pub buttons: Vec<(Action, Rect)>,
    /// Where the lines are drawn, and the only part of them a press reaches.
    pub rows_area: Rect,
    /// Only the lines that are really on the window.
    pub rows: Vec<RowLayout>,
    pub note: Rect,
    pub bar: Scrollbar,
    pub extent: Extent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldBox {
    pub area: Rect,
    pub text: Rect,
    pub note: Rect,
}

impl FieldBox {
    fn of(area: Rect) -> Self {
        Self {
            area,
            text: area.inset_xy(theme::role_field_padding(), 0),
            note: Rect::new(area.x, area.bottom(), area.width, 20),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LabeledRow {
    pub label: Rect,
    pub value: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttributeLayout {
    pub at: usize,
    pub key: FieldBox,
    pub value: FieldBox,
    pub remove: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetailLayout {
    pub area: Rect,
    pub buttons: Vec<(Action, Rect)>,
    pub card: Rect,
    pub name_label: Rect,
    pub name: FieldBox,
    pub attributes_heading: Rect,
    /// The attribute rows are painted and reached only inside this viewport.
    pub attributes_area: Rect,
    pub attributes: Vec<AttributeLayout>,
    pub attributes_bar: Scrollbar,
    pub attributes_extent: Extent,
    pub add_attribute: Rect,
    pub created: LabeledRow,
    pub modified: LabeledRow,
    pub secret_label: Rect,
    pub secret: FieldBox,
    pub reveal: Rect,
    pub save: Rect,
    pub note: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialogLayout {
    pub frame: dialog::Placed,
    pub card: Rect,
    pub confirm: Rect,
    pub cancel: Rect,
}

#[must_use]
pub fn dialog_answers(open: &Dialog) -> [dialog::Button<'static>; 2] {
    [
        dialog::Button::new(open.confirm_label(), Look::Danger),
        dialog::Button::plain(crate::service_locale::text(
            crate::pages::keyrings::dialog::CANCEL_BUTTON,
        )),
    ]
}

#[must_use]
pub fn dialog_spec<'a>(
    app: &App,
    open: &'a Dialog,
    title: &'a str,
    answers: &'a [dialog::Button<'a>],
) -> dialog::Spec<'a> {
    dialog::Spec::new(title, open.note(), answers)
        .width(theme::dialog_width())
        .focused(match app.focus {
            Focus::DialogConfirm => Some(0),
            Focus::DialogCancel => Some(1),
            _ => None,
        })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub window: Rect,
    pub body: Rect,
    pub split: Split,
    pub sidebar: SidebarLayout,
    pub detail: DetailLayout,
    pub dialog: Option<DialogLayout>,
    pub status: Rect,
}

pub fn retry_area(status: Rect) -> Rect {
    status.split_right(theme::save_width()).1.inset_xy(2, 2)
}

impl Layout {
    /// Hit-tests a point; when a dialog is open, only the dialog answers so controls behind it
    /// cannot be hit.
    #[must_use]
    pub fn target(&self, x: f64, y: f64) -> Option<Target> {
        if let Some(dialog) = self.dialog.as_ref() {
            if dialog.confirm.holds(x, y) {
                return Some(Target::DialogConfirm);
            }
            if dialog.cancel.holds(x, y) {
                return Some(Target::DialogCancel);
            }
            return None;
        }
        if retry_area(self.status).holds(x, y) {
            return Some(Target::RetrySave);
        }
        for (action, area) in self.sidebar.buttons.iter().chain(&self.detail.buttons) {
            if area.holds(x, y) {
                return Some(Target::Action(*action));
            }
        }
        if self.sidebar.rows_area.holds(x, y) {
            let row = self.sidebar.rows.iter().find(|row| row.area.holds(x, y))?;
            return Some(Target::Row(row.row));
        }
        let detail = &self.detail;
        if detail.name.area.holds(x, y) {
            return Some(Target::Label);
        }
        if detail.attributes_area.holds(x, y) {
            for row in &detail.attributes {
                for (area, target) in [
                    (row.remove, Target::RemoveAttribute(row.at)),
                    (row.key.area, Target::AttributeKey(row.at)),
                    (row.value.area, Target::AttributeValue(row.at)),
                ] {
                    if area.holds(x, y) {
                        return Some(target);
                    }
                }
            }
        }
        for (area, target) in [
            (detail.add_attribute, Target::AddAttribute),
            (detail.secret.area, Target::Secret),
            (detail.reveal, Target::Reveal),
            (detail.save, Target::Save),
        ] {
            if area.holds(x, y) {
                return Some(target);
            }
        }
        None
    }

    /// The part of the window `target` stands in now, cut to the list or
    /// rows that scroll it; nothing when it is not laid out, scrolled away or
    /// hidden behind a dialog.
    #[must_use]
    pub fn shown(&self, target: Target) -> Option<Rect> {
        let within = |area: Rect, clip: Rect| Some(area.intersect(clip));
        let area = match (target, self.dialog.as_ref()) {
            (Target::DialogConfirm, Some(dialog)) => Some(dialog.confirm),
            (Target::DialogCancel, Some(dialog)) => Some(dialog.cancel),
            (_, Some(_)) | (Target::DialogConfirm | Target::DialogCancel, None) => None,
            (Target::RetrySave, None) => Some(retry_area(self.status)),
            (Target::Action(action), None) => self
                .sidebar
                .buttons
                .iter()
                .chain(&self.detail.buttons)
                .find(|(one, _)| *one == action)
                .map(|(_, area)| *area),
            (Target::Row(row), None) => self
                .sidebar
                .rows
                .iter()
                .find(|one| one.row == row)
                .and_then(|one| within(one.area, self.sidebar.rows_area)),
            (Target::Label, None) => Some(self.detail.name.area),
            (
                Target::AttributeKey(at) | Target::AttributeValue(at) | Target::RemoveAttribute(at),
                None,
            ) => self
                .detail
                .attributes
                .iter()
                .find(|row| row.at == at)
                .and_then(|row| {
                    let area = match target {
                        Target::AttributeKey(_) => row.key.area,
                        Target::AttributeValue(_) => row.value.area,
                        _ => row.remove,
                    };
                    within(area, self.detail.attributes_area)
                }),
            (Target::AddAttribute, None) => Some(self.detail.add_attribute),
            (Target::Secret, None) => Some(self.detail.secret.area),
            (Target::Reveal, None) => Some(self.detail.reveal),
            (Target::Save, None) => Some(self.detail.save),
        }?;
        Some(area.intersect(self.window)).filter(|area| !area.is_empty())
    }

    /// Where the text inside one box is drawn, which is where a caret placed
    /// by the pointer has to be measured against.
    #[must_use]
    pub fn field_text_area(&self, target: Target) -> Option<Rect> {
        match target {
            Target::Label => Some(self.detail.name.text),
            Target::AttributeKey(at) | Target::AttributeValue(at) => self
                .detail
                .attributes
                .iter()
                .find(|row| row.at == at)
                .map(|row| {
                    let field = if matches!(target, Target::AttributeKey(_)) {
                        row.key
                    } else {
                        row.value
                    };
                    field.text.intersect(self.detail.attributes_area)
                })
                .filter(|area| !area.is_empty()),
            Target::Secret => Some(self.detail.secret.text),
            _ => None,
        }
    }

    /// Test-only button lookup (the painter walks both toolbars in order directly).
    #[cfg(test)]
    #[must_use]
    pub fn button(&self, action: Action) -> Option<Rect> {
        self.sidebar
            .buttons
            .iter()
            .chain(&self.detail.buttons)
            .find(|(one, _)| *one == action)
            .map(|(_, area)| *area)
    }
}

#[must_use]
pub fn compute(app: &App) -> Layout {
    let window = Rect::new(0, 0, app.width, app.height);
    let (middle, status) = window.split_bottom(Style::document().height);
    let body = middle.inset(theme::role_padding());
    let split = app.column_split.layout(body, 1, &divider_style());

    Layout {
        window,
        body,
        split,
        sidebar: sidebar(app, split.first),
        detail: detail(app, split.second),
        dialog: app
            .dialog
            .as_ref()
            .map(|dialog| self::dialog(app, dialog, window)),
        status,
    }
}

fn split_scrollbar(area: Rect, content_height: i32) -> (Rect, Rect) {
    if content_height > area.height {
        let (content, track) = area.split_right(theme::role_scrollbar_width());
        (content.split_right(theme::role_gap() / 2).0, track)
    } else {
        (area, Rect::EMPTY)
    }
}

fn sidebar(app: &App, area: Rect) -> SidebarLayout {
    let (heading, rest) = area.split_top(theme::field_height());
    let lines = Action::KEYRING.len().div_ceil(
        usize::try_from(theme::KEYRING_BUTTON_COLUMNS).expect("a positive number of columns"),
    );
    let toolbar_height = i32::try_from(lines).unwrap_or(1)
        * (theme::small_button_height() + theme::role_gap() / 2)
        - theme::role_gap() / 2;
    let (toolbar, below) = rest.split_top(toolbar_height);
    let below = below.split_top(theme::role_gap()).1;

    let mut buttons = Vec::new();
    let column_width = (toolbar.width
        - (theme::KEYRING_BUTTON_COLUMNS - 1) * theme::role_gap() / 2)
        / theme::KEYRING_BUTTON_COLUMNS;
    for (at, action) in Action::KEYRING.into_iter().enumerate() {
        let at = i32::try_from(at).unwrap_or(0);
        let (row, column) = (
            at / theme::KEYRING_BUTTON_COLUMNS,
            at % theme::KEYRING_BUTTON_COLUMNS,
        );
        buttons.push((
            action,
            Rect::new(
                toolbar.x + column * (column_width + theme::role_gap() / 2),
                toolbar.y + row * (theme::small_button_height() + theme::role_gap() / 2),
                column_width.max(0),
                theme::small_button_height(),
            ),
        ));
    }

    let rows = app.rows();
    let flow = ViewportFlow::new(rows.iter().map(|row| App::row_height(*row)));
    let content_height = flow.total();
    let (rows_area, track) = split_scrollbar(below, content_height);

    let extent = Extent::pixels(content_height, rows_area.height);
    let scroll = i32::try_from(app.list_scroll.within(extent)).unwrap_or(0);
    let mut laid_out = Vec::new();
    let mut at = flow.index_at(scroll);
    while at < rows.len() {
        let top = rows_area.y + flow.height_above(at) - scroll;
        if top >= rows_area.bottom() {
            break;
        }
        let row = rows[at];
        let area = Rect::new(rows_area.x, top, rows_area.width, App::row_height(row));
        laid_out.push(row_layout(row, area));
        at += 1;
    }

    let bar = app.list_scroll.bar(track, extent);

    SidebarLayout {
        area,
        heading: heading.inset_xy(theme::role_gap(), 0),
        buttons,
        rows_area,
        rows: laid_out,
        note: below.inset_xy(theme::role_gap(), theme::role_gap()),
        bar,
        extent,
    }
}

fn row_layout(row: Row, area: Rect) -> RowLayout {
    let indent = match row {
        Row::Keyring(_) => theme::role_gap(),
        Row::Item(_) => theme::role_gap() + theme::item_indent(),
    };
    let inside = Rect::new(
        area.x + indent,
        area.y,
        (area.width - indent - theme::role_gap()).max(0),
        area.height,
    );
    let (text, mark) = inside.split_right(theme::mark_size());
    let text = text.split_right(theme::role_gap() / 2).0;
    let (label, state) = match row {
        Row::Keyring(_) => text.inset_xy(0, 4).split_top(theme::keyring_label_height()),
        Row::Item(_) => (text, Rect::EMPTY),
    };
    RowLayout {
        row,
        area,
        label,
        state,
        mark: Rect::centred_in(mark, theme::mark_size(), theme::mark_size()),
    }
}

fn detail(app: &App, area: Rect) -> DetailLayout {
    let (toolbar, rest) = area.split_top(theme::small_button_height());
    let card = rest.split_top(theme::role_gap()).1;

    let mut buttons = Vec::new();
    let mut x = toolbar.x;
    for action in Action::ITEM {
        let width = 96.min((toolbar.right() - x).max(0));
        buttons.push((
            action,
            Rect::new(x, toolbar.y, width, theme::small_button_height()),
        ));
        x += width + theme::role_gap();
    }

    let inside = card.inset(theme::role_padding());
    let label_width = theme::label_width().min((inside.width - 160).max(0));
    let date_height = theme::field_height() - 6;
    let footer_height =
        2 * date_height + theme::role_gap() * 2 + theme::field_height() + theme::button_height();
    let (above, footer) = inside.split_bottom(footer_height);
    let mut y = inside.y;

    let name = Rect::new(inside.x, y, inside.width, theme::field_height());
    let (name_label, name_field) = name.split_left(label_width);
    y += theme::field_height() + 20 + theme::role_row_gap() + theme::role_gap() / 2;

    let heading = Rect::new(inside.x, y, inside.width, theme::small_button_height());
    let (attributes_heading, add_attribute) = heading.split_right(64);
    let attributes_heading = attributes_heading.split_right(theme::role_gap()).0;
    y = heading.bottom() + theme::role_row_gap() / 2;

    let viewport = Rect::new(
        inside.x,
        y,
        inside.width,
        (above.bottom() - theme::role_gap() - y).max(0),
    );
    let stride = attribute_row_height();
    let attr_count = app.form.attributes.len();
    let content_height = i32::try_from(attr_count)
        .unwrap_or(i32::MAX)
        .saturating_mul(stride)
        - if attr_count == 0 {
            0
        } else {
            theme::role_row_gap() / 2
        };
    let (attributes_area, track) = split_scrollbar(viewport, content_height);
    let attributes_extent = Extent::pixels(content_height, attributes_area.height);
    let offset = i32::try_from(app.form.scroll.within(attributes_extent)).unwrap_or(0);
    let attributes_bar = app.form.scroll.bar(track, attributes_extent);

    let mut attributes = Vec::new();
    for at in 0..attr_count {
        let top = attributes_area
            .y
            .saturating_add(i32::try_from(at).unwrap_or(i32::MAX).saturating_mul(stride))
            .saturating_sub(offset);
        let row = Rect::new(
            attributes_area.x,
            top,
            attributes_area.width,
            theme::field_height(),
        );
        if row.intersect(attributes_area).is_empty() {
            continue;
        }
        let (pair, remove) = row.split_right(theme::remove_size());
        let pair = pair.split_right(theme::role_gap() / 2).0;
        let key_width = theme::attribute_key_width().min((pair.width / 2).max(0));
        let (key, value) = pair.split_left(key_width);
        let value = value.split_left(theme::role_gap() / 2).1;
        attributes.push(AttributeLayout {
            at,
            key: FieldBox::of(key),
            value: FieldBox::of(value),
            remove: Rect::centred_in(remove, theme::remove_size(), theme::remove_size()),
        });
    }
    y = footer.y;
    let (created_label, created_value) =
        Rect::new(inside.x, y, inside.width, date_height).split_left(label_width);
    y += date_height;
    let (modified_label, modified_value) =
        Rect::new(inside.x, y, inside.width, date_height).split_left(label_width);
    y += date_height + theme::role_gap();

    let (secret_label, secret_rest) =
        Rect::new(inside.x, y, inside.width, theme::field_height()).split_left(label_width);
    let (secret_field, reveal) = secret_rest.split_right(theme::reveal_width());
    let secret_field = secret_field.split_right(theme::role_gap()).0;

    // Attributes give up their room to the fixed footer, so Show and Save
    // stay reachable however many rows the item has.
    let save = Rect::new(
        inside.right() - theme::save_width(),
        inside.bottom().saturating_sub(theme::button_height()),
        theme::save_width(),
        theme::button_height(),
    )
    .intersect(card);

    DetailLayout {
        area,
        buttons,
        card,
        name_label: name_label.split_right(theme::role_gap()).0,
        name: FieldBox::of(name_field),
        attributes_heading,
        attributes_area,
        attributes,
        attributes_bar,
        attributes_extent,
        add_attribute,
        created: LabeledRow {
            label: created_label,
            value: created_value,
        },
        modified: LabeledRow {
            label: modified_label,
            value: modified_value,
        },
        secret_label,
        secret: FieldBox::of(secret_field),
        reveal,
        save,
        note: inside.split_top(theme::field_height() * 2).0,
    }
}

/// The distance between the starts of two attribute rows, in scroll pixels.
#[must_use]
pub fn attribute_row_height() -> i32 {
    theme::field_height() + 20 + theme::role_row_gap() / 2
}

fn dialog(app: &App, dialog: &Dialog, window: Rect) -> DialogLayout {
    let title = dialog.title();
    let answers = dialog_answers(dialog);
    let frame = dialog::layout(
        window,
        &app.text,
        &dialog_spec(app, dialog, &title, &answers),
        &dialog::DialogStyle::standard(),
    );
    DialogLayout {
        card: frame.panel,
        confirm: frame.buttons[0],
        cancel: frame.buttons[1],
        frame,
    }
}

#[cfg(test)]
mod tests {
    use super::compute;
    use crate::pages::keyrings::app::{Action, Row, Target};
    use crate::pages::keyrings::dialog::Kind;
    use crate::pages::keyrings::fixture::{app, filled, filled_item, many_items};
    use crate::pages::keyrings::theme;
    use seeddesk_app_widgets::scroll_view::ScrollView;
    use seeddesk_settings_ui::test_support::rect_centre;

    #[track_caller]
    fn drag_split(app: &mut crate::pages::keyrings::app::App, to_x: f64, time: u32) {
        let split = compute(app).split;
        let (x, y) = rect_centre(split.grip);
        assert!(app.column_split.press(&split, x, y, time).taken);
        app.column_split.motion(&split, to_x, y);
        assert!(app.column_split.release().taken);
    }

    #[test]
    fn every_control_is_reachable_where_it_is_drawn() {
        let app = filled_item(0);
        let layout = compute(&app);

        for action in Action::ALL {
            let area = layout.button(action).expect("every action has a button");
            assert!(!area.is_empty(), "{action:?} has no room");
            let (x, y) = rect_centre(area);
            assert_eq!(layout.target(x, y), Some(Target::Action(action)));
        }
        for (target, area) in [
            (Target::Label, layout.detail.name.area),
            (Target::AddAttribute, layout.detail.add_attribute),
            (Target::Secret, layout.detail.secret.area),
            (Target::Reveal, layout.detail.reveal),
            (Target::Save, layout.detail.save),
        ] {
            assert!(!area.is_empty(), "{target:?} has no room");
            let (x, y) = rect_centre(area);
            assert_eq!(layout.target(x, y), Some(target));
        }
        for row in &layout.detail.attributes {
            for (target, area) in [
                (Target::AttributeKey(row.at), row.key.area),
                (Target::AttributeValue(row.at), row.value.area),
                (Target::RemoveAttribute(row.at), row.remove),
            ] {
                let (x, y) = rect_centre(area);
                assert_eq!(layout.target(x, y), Some(target));
            }
        }
        for row in &layout.sidebar.rows {
            let (x, y) = rect_centre(row.area);
            assert_eq!(layout.target(x, y), Some(Target::Row(row.row)));
        }
    }

    #[test]
    fn nothing_runs_off_the_window_at_any_size_it_can_be() {
        let mut app = filled_item(0);
        for width in [
            i32::try_from(theme::MINIMUM_WIDTH).unwrap(),
            theme::INITIAL_WIDTH,
            1600,
        ] {
            for height in [
                i32::try_from(theme::MINIMUM_HEIGHT).unwrap(),
                theme::INITIAL_HEIGHT,
                1100,
            ] {
                app.resized(width, height);
                let layout = compute(&app);
                let mut areas = vec![
                    layout.body,
                    layout.sidebar.area,
                    layout.sidebar.rows_area,
                    layout.detail.area,
                    layout.detail.card,
                    layout.detail.save,
                    layout.status,
                ];
                areas.extend(layout.sidebar.buttons.iter().map(|(_, area)| *area));
                areas.extend(layout.detail.buttons.iter().map(|(_, area)| *area));
                areas.extend(layout.sidebar.rows.iter().map(|row| row.area));
                for area in areas {
                    assert_eq!(
                        area.intersect(layout.window),
                        area,
                        "{area:?} runs off a {width}x{height} window"
                    );
                }
            }
        }
    }

    #[test]
    fn the_panels_start_at_the_top_under_the_windows_own_header() {
        let layout = compute(&filled_item(0));
        assert_eq!(layout.body.y, theme::role_padding());
        assert_eq!(layout.sidebar.area.y, layout.body.y);
        assert_eq!(layout.detail.area.y, layout.body.y);
    }

    #[test]
    fn the_column_and_the_card_never_stand_on_each_other() {
        let app = filled_item(0);
        let layout = compute(&app);
        assert!(layout.sidebar.area.intersect(layout.detail.area).is_empty());
        for row in &layout.sidebar.rows {
            assert!(row.area.intersect(layout.detail.area).is_empty());
            assert_eq!(row.mark.intersect(row.area), row.mark);
        }
    }

    #[test]
    fn the_column_is_as_wide_as_its_divider_says() {
        let mut app = filled_item(0);
        let before = compute(&app);
        assert_eq!(
            before.sidebar.area.width,
            seeddesk_ui::appearance::metric(292)
        );
        assert_eq!(
            before.detail.area.x,
            before.sidebar.area.right() + theme::role_padding(),
            "the gap between the two panels is the divider"
        );
        let grip_x = rect_centre(before.split.grip).0;
        drag_split(&mut app, grip_x + 30.0, 0);
        let after = compute(&app);
        assert_eq!(after.sidebar.area.width, before.sidebar.area.width + 30);
        assert_eq!(after.detail.area.x, before.detail.area.x + 30);
        assert_eq!(after.detail.area.right(), before.detail.area.right());

        drag_split(&mut app, 5_000.0, 1_000);
        assert_eq!(
            compute(&app).detail.area.width,
            theme::sidebar_sizes().other_least,
            "the card keeps its least"
        );
        drag_split(&mut app, -5_000.0, 2_000);
        assert_eq!(
            compute(&app).sidebar.area.width,
            theme::sidebar_sizes().least
        );
    }

    #[test]
    fn only_the_lines_on_the_window_are_laid_out() {
        let mut app = many_items(400);
        app.select_row(Row::Keyring(0));
        let all = app.rows().len();
        let shown = compute(&app).sidebar.rows.len();
        assert!(shown > 0 && shown < all, "{shown} of {all}");
        assert_eq!(compute(&app).sidebar.rows[0].row, Row::Keyring(0));

        let lines = theme::keyring_row_height() + theme::item_row_height() * 5;
        app.list_scroll = ScrollView::at(usize::try_from(lines).unwrap());
        let scrolled = compute(&app);
        assert_eq!(scrolled.sidebar.rows[0].row, Row::Item(5));
        assert!(
            !scrolled.sidebar.bar.thumb.is_empty(),
            "there is more than fits"
        );
        assert_eq!(
            scrolled
                .sidebar
                .bar
                .thumb
                .intersect(scrolled.sidebar.bar.track),
            scrolled.sidebar.bar.thumb
        );
    }

    #[test]
    fn a_column_that_fits_has_no_scrollbar() {
        let app = filled();
        let layout = compute(&app);
        assert!(layout.sidebar.bar.thumb.is_empty());
        assert!(layout.sidebar.bar.track.is_empty());
        assert_eq!(layout.sidebar.rows.len(), app.rows().len());
    }

    #[test]
    fn an_items_line_is_indented_under_its_keyring() {
        let mut app = filled();
        app.select_row(Row::Keyring(0));
        let layout = compute(&app);
        let keyring = layout.sidebar.rows[0];
        let item = layout.sidebar.rows[1];
        assert_eq!(keyring.row, Row::Keyring(0));
        assert_eq!(item.row, Row::Item(0));
        assert!(item.label.x > keyring.label.x);
        assert!(item.area.height < keyring.area.height);
        assert!(
            !keyring.state.is_empty(),
            "a keyring says what state it is in"
        );
        assert!(item.state.is_empty(), "an item has only its name");
    }

    #[test]
    fn a_dialog_covers_the_window_it_is_asked_over() {
        let mut app = filled_item(0);
        let behind = compute(&app);
        let (x, y) = rect_centre(behind.detail.save);
        assert_eq!(behind.target(x, y), Some(Target::Save));

        app.open_dialog(Kind::DeleteItem {
            item: "/c/login/1".to_owned(),
            label: "Mail".to_owned(),
        });
        let layout = compute(&app);
        let dialog = layout.dialog.as_ref().expect("the dialog is laid out");
        assert_eq!(layout.target(x, y), None, "the window behind is not there");
        let (x, y) = rect_centre(dialog.confirm);
        assert_eq!(layout.target(x, y), Some(Target::DialogConfirm));
        let (x, y) = rect_centre(dialog.cancel);
        assert_eq!(layout.target(x, y), Some(Target::DialogCancel));
        assert!(dialog.confirm.intersect(dialog.cancel).is_empty());
        assert_eq!(dialog.card.intersect(layout.window), dialog.card);
    }

    #[test]
    fn a_dialog_that_asks_nothing_is_only_its_two_buttons() {
        let mut app = filled_item(0);
        app.open_dialog(Kind::DeleteItem {
            item: "/c/login/1".to_owned(),
            label: "Mail".to_owned(),
        });
        let layout = compute(&app);
        let dialog = layout.dialog.as_ref().expect("the dialog is laid out");
        assert!(!dialog.confirm.is_empty());
        assert!(!dialog.cancel.is_empty());
        assert!(dialog.card.height < theme::INITIAL_HEIGHT);
    }

    #[test]
    fn every_boxs_text_stays_inside_the_box() {
        let app = filled_item(0);
        let layout = compute(&app);
        for field in [layout.detail.name, layout.detail.secret] {
            assert_eq!(field.text.intersect(field.area), field.text);
            assert!(field.text.width > 0);
        }
        for row in &layout.detail.attributes {
            assert_eq!(row.key.text.intersect(row.key.area), row.key.text);
            assert_eq!(row.value.text.intersect(row.value.area), row.value.text);
            assert!(row.key.area.intersect(row.value.area).is_empty());
        }
    }

    #[test]
    fn the_background_is_not_a_button() {
        let app = app();
        let layout = compute(&app);
        assert_eq!(layout.target(2.0, 2.0), None);
        let (x, y) = rect_centre(layout.status);
        assert_eq!(layout.target(x, y), None);
    }
}
