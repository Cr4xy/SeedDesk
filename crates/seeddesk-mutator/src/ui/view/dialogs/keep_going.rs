//! Modal card shared by Keep Going goals and chat path access. Reuses the Review PR / New App /
//! Archive color pairs already checked by the shipped-theme readability checker.

use super::*;
use crate::frontend::keep_going::{FieldCardPurpose, KeepGoingControl, KeepGoingDialog};
use crate::ui::view::panels_localization::text as panel_text;
use seeddesk_ui::appearance::metric;

const KEEP_GOING_PADDING: i32 = 24;
const KEEP_GOING_MAX_WIDTH: i32 = 560;
const KEEP_GOING_MARGIN: i32 = 24;
/// How many wrapped rows of the goal the field shows at once where the
/// window has the room. A longer goal scrolls inside the field.
const KEEP_GOING_GOAL_ROWS: i32 = 7;
/// A path is one line, which may wrap once where it is long.
const PATH_ROWS: i32 = 2;

fn field_rows(purpose: FieldCardPurpose) -> i32 {
    match purpose {
        FieldCardPurpose::Goal => KEEP_GOING_GOAL_ROWS,
        FieldCardPurpose::Path => PATH_ROWS,
    }
}

/// Every label the primary answer may show, for the card's width.
fn confirm_keys(purpose: FieldCardPurpose) -> &'static [&'static str] {
    match purpose {
        FieldCardPurpose::Goal => &[
            "keep_going.dialog.start",
            "keep_going.dialog.save",
            "keep_going.dialog.saving",
        ],
        FieldCardPurpose::Path => &["path_access.dialog.add", "path_access.dialog.adding"],
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct KeepGoingDialogLayout {
    pub(crate) card: Area,
    pub(crate) title_baseline: i32,
    pub(crate) explanation: Vec<String>,
    pub(crate) explanation_top: i32,
    pub(crate) goal: TemplateMessageLayout,
    /// Where the line saying what went wrong, or which keys do what, rests.
    pub(crate) status_baseline: i32,
    pub(crate) confirm: Area,
    pub(crate) cancel: Area,
}

fn line_height() -> i32 {
    metric(18)
}

pub(crate) fn keep_going_confirm_label(dialog: &KeepGoingDialog) -> &'static str {
    if dialog.purpose == FieldCardPurpose::Path {
        return panel_text(if dialog.saving > 0 {
            "path_access.dialog.adding"
        } else {
            "path_access.dialog.add"
        });
    }
    panel_text(if dialog.saving > 0 {
        "keep_going.dialog.saving"
    } else if dialog.changing {
        "keep_going.dialog.save"
    } else {
        "keep_going.dialog.start"
    })
}

pub(crate) fn keep_going_dialog_layout(
    font: &Font,
    purpose: FieldCardPurpose,
    sidebar: i32,
    width: u32,
    height: u32,
) -> KeepGoingDialogLayout {
    let theme = mutator_theme();
    let label_size = theme.text(theme.typography().dialogs.new_app_label);
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let column = (width - sidebar).max(1);
    let card_width = (column - KEEP_GOING_MARGIN * 2)
        .min(KEEP_GOING_MAX_WIDTH)
        .max(metric(280).min(width));
    let inner = (card_width - KEEP_GOING_PADDING * 2).max(1);
    let explanation = wrap_text(
        font,
        panel_text(purpose.words().explanation),
        inner,
        label_size,
    );
    let mut y = KEEP_GOING_PADDING;
    let title_baseline = y + metric(22);
    y += metric(34);
    let explanation_top = y;
    y += line_height() * explanation.len() as i32 + metric(14);
    let goal_top = y;
    let pane_chrome = HOVER_CARD_PADDING * 2 + hover_card_heading_height();
    let wanted_pane = pane_chrome + hover_card_line_height() * field_rows(purpose);
    let smallest_pane = pane_chrome + hover_card_line_height();
    let button_height = metric(34);
    // Everything under the field: the status line and the answers.
    let below = metric(10) + metric(24) + button_height + KEEP_GOING_PADDING;
    let room = height - KEEP_GOING_MARGIN.min(height / 8) * 2;
    let pane_height = (room - goal_top - below).clamp(smallest_pane, wanted_pane);
    y += pane_height + metric(10);
    let status_baseline = y + metric(14);
    y += metric(24);
    let confirm_width = confirm_keys(purpose)
        .iter()
        .map(|key| text_width(font, panel_text(key), label_size).ceil() as i32)
        .max()
        .unwrap_or(0)
        + metric(40);
    let cancel_width = text_width(font, panel_text("keep_going.dialog.cancel"), label_size).ceil()
        as i32
        + metric(36);
    let button_top = y;
    y += button_height + KEEP_GOING_PADDING;
    let card_height = y.min(room.max(1)).max(1);
    let card = Area {
        x: sidebar + (column - card_width) / 2,
        y: ((height - card_height) / 2).max(0),
        width: card_width,
        height: card_height,
    };
    let left = card.x + KEEP_GOING_PADDING;
    let confirm = Area {
        x: left + inner - confirm_width,
        y: card.y + button_top,
        width: confirm_width,
        height: button_height,
    };
    let cancel = Area {
        x: confirm.x - metric(10) - cancel_width,
        width: cancel_width,
        ..confirm
    };
    KeepGoingDialogLayout {
        card,
        title_baseline: card.y + title_baseline,
        explanation,
        explanation_top: card.y + explanation_top,
        goal: template_message_layout(Area {
            x: left,
            y: card.y + goal_top,
            width: inner,
            height: pane_height,
        }),
        status_baseline: card.y + status_baseline,
        confirm,
        cancel,
    }
}

/// What a press at `position` reaches while the card stands. A press beside
/// the card puts it away.
pub(crate) fn keep_going_dialog_target(
    layout: &KeepGoingDialogLayout,
    position: (f64, f64),
) -> ClickTarget {
    let (x, y) = position;
    let control = if !x.is_finite() || !y.is_finite() || !layout.card.contains(x, y) {
        KeepGoingControl::Shade
    } else if layout.goal.pane.contains(x, y) {
        KeepGoingControl::Goal
    } else if layout.confirm.contains(x, y) {
        KeepGoingControl::Confirm
    } else if layout.cancel.contains(x, y) {
        KeepGoingControl::Cancel
    } else {
        KeepGoingControl::Card
    };
    ClickTarget::KeepGoing(control)
}

pub(crate) fn render_keep_going_dialog(
    canvas: &mut Canvas<'_>,
    font: &Font,
    dialog: &KeepGoingDialog,
    layout: &KeepGoingDialogLayout,
    width: u32,
    height: u32,
    caret_visible: bool,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().dialogs;
    let typography = theme.typography();
    let label_size = theme.text(typography.dialogs.new_app_label);
    let subtitle_color = theme.color(palette.subtitle);
    veil_rect(
        canvas,
        0,
        0,
        i32::try_from(width).unwrap_or(i32::MAX),
        i32::try_from(height).unwrap_or(i32::MAX),
        theme.veil(palette.archive_veil),
    );
    let card = layout.card;
    let words = dialog.purpose.words();
    skins::on(canvas).dialog(card, &looks::dialogs::archive_card());
    let left = card.x + KEEP_GOING_PADDING;
    let inner = (card.width - KEEP_GOING_PADDING * 2).max(1);
    draw_fitted_text(
        canvas,
        font.heading(),
        left,
        layout.title_baseline,
        panel_text(words.title),
        inner,
        theme.text(typography.card.trusted_title),
        theme.color(palette.title),
    );
    for (index, line) in layout.explanation.iter().enumerate() {
        draw_text(
            canvas,
            font,
            left,
            layout.explanation_top + metric(13) + index as i32 * line_height(),
            line,
            label_size,
            subtitle_color,
        );
    }
    render_wrapped_field(
        canvas,
        font,
        WrappedFieldView {
            layout: layout.goal,
            cache: &dialog.layout,
            editor: &dialog.editor,
            scroll: dialog.scroll,
            line_start: dialog.line_start,
            focused: true,
        },
        caret_visible,
        WrappedFieldWords {
            heading: panel_text(words.field),
            placeholder: panel_text(words.placeholder),
            failed: panel_text(words.failed),
            loading: panel_text(words.loading),
        },
    );
    let (status, color) = match &dialog.error {
        Some(error) => (&**error, theme.color(palette.new_app_error)),
        None => (panel_text(words.keys), subtitle_color),
    };
    draw_fitted_text(
        canvas,
        font,
        left,
        layout.status_baseline,
        status,
        inner,
        label_size,
        color,
    );
    draw_skinned_button(
        canvas,
        font,
        layout.cancel,
        &looks::dialogs::archive_answer(false),
        State::REST,
        layout.cancel.y + layout.cancel.height / 2 + metric(5),
        panel_text("keep_going.dialog.cancel"),
        label_size,
        theme.color(palette.archive_button_label),
    );
    // Nothing blank switches Keep Going on, and a goal being saved is not
    // saved twice, so the answer stands disabled meanwhile.
    draw_skinned_button(
        canvas,
        font,
        layout.confirm,
        &looks::dialogs::new_app_create(),
        State::REST.disabled(dialog.goal_is_blank() || dialog.saving > 0),
        layout.confirm.y + layout.confirm.height / 2 + metric(5),
        keep_going_confirm_label(dialog),
        label_size,
        theme.color(palette.new_app_create_label),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    fn dialog(goal: &str) -> KeepGoingDialog {
        KeepGoingDialog {
            purpose: FieldCardPurpose::Goal,
            chats: vec!["0".repeat(32)],
            changing: false,
            layout: Box::default(),
            editor: Editor::with_text(goal.to_owned()),
            history: Default::default(),
            column: None,
            line_start: None,
            scroll: 0,
            paste_target: String::new(),
            error: None,
            saving: 0,
        }
    }

    fn middle(area: Area) -> (f64, f64) {
        (
            f64::from(area.x + area.width / 2),
            f64::from(area.y + area.height / 2),
        )
    }

    #[test]
    fn the_goal_card_routes_its_field_answers_and_shade_apart() {
        let font = test_font();
        for (width, height) in [(1200, 800), (700, 360)] {
            let layout =
                keep_going_dialog_layout(&font, FieldCardPurpose::Goal, 240, width, height);
            let card = layout.card;
            for area in [layout.goal.pane, layout.confirm, layout.cancel] {
                assert!(
                    area.x >= card.x
                        && area.y >= card.y
                        && area.x + area.width <= card.x + card.width
                        && area.y + area.height <= card.y + card.height,
                    "{area:?} lies inside {card:?} in a {width}x{height} window"
                );
            }
            assert!(layout.cancel.x + layout.cancel.width <= layout.confirm.x);
            assert!(layout.goal.rows >= 1);
            assert_eq!(
                keep_going_dialog_target(&layout, middle(layout.goal.pane)),
                ClickTarget::KeepGoing(KeepGoingControl::Goal)
            );
            assert_eq!(
                keep_going_dialog_target(&layout, middle(layout.confirm)),
                ClickTarget::KeepGoing(KeepGoingControl::Confirm)
            );
            assert_eq!(
                keep_going_dialog_target(&layout, middle(layout.cancel)),
                ClickTarget::KeepGoing(KeepGoingControl::Cancel)
            );
            assert_eq!(
                keep_going_dialog_target(
                    &layout,
                    (f64::from(card.x + 4), f64::from(layout.title_baseline))
                ),
                ClickTarget::KeepGoing(KeepGoingControl::Card)
            );
            assert_eq!(
                keep_going_dialog_target(&layout, (f64::from(card.x - 4), f64::from(card.y))),
                ClickTarget::KeepGoing(KeepGoingControl::Shade)
            );
        }
        let roomy = keep_going_dialog_layout(&font, FieldCardPurpose::Goal, 240, 1200, 800);
        assert_eq!(roomy.goal.rows, KEEP_GOING_GOAL_ROWS as usize);
    }

    #[test]
    fn the_goal_card_says_what_its_answer_does_and_its_words_fit() {
        let font = test_font();
        let mut dialog = dialog("");
        assert_eq!(keep_going_confirm_label(&dialog), "Start");
        assert!(dialog.goal_is_blank());
        dialog.changing = true;
        assert_eq!(keep_going_confirm_label(&dialog), "Save");
        dialog.saving = 1;
        assert_eq!(keep_going_confirm_label(&dialog), "Saving…");
        let layout = keep_going_dialog_layout(&font, FieldCardPurpose::Goal, 240, 1200, 800);
        let inner = layout.card.width - KEEP_GOING_PADDING * 2;
        assert!(layout.explanation.len() <= 4, "{:?}", layout.explanation);
        let theme = mutator_theme();
        let label_size = theme.text(theme.typography().dialogs.new_app_label);
        for key in [
            "keep_going.dialog.keys",
            "keep_going.dialog.error.blank",
            "keep_going.dialog.error.too_long",
            "keep_going.dialog.error.save",
        ] {
            assert!(
                text_width(&font, panel_text(key), label_size) <= inner as f32,
                "{key} fits the card"
            );
        }
        for key in ["keep_going.dialog.goal", "keep_going.dialog.placeholder"] {
            assert!(
                text_width(&font, panel_text(key), hover_card_text_size())
                    <= layout.goal.width as f32,
                "{key} fits the field"
            );
        }
    }

    #[test]
    fn the_path_card_says_what_it_adds_and_its_words_fit() {
        let font = test_font();
        let mut dialog = dialog("");
        dialog.purpose = FieldCardPurpose::Path;
        assert_eq!(keep_going_confirm_label(&dialog), "Add");
        dialog.saving = 1;
        assert_eq!(keep_going_confirm_label(&dialog), "Adding…");
        let layout = keep_going_dialog_layout(&font, FieldCardPurpose::Path, 240, 1200, 800);
        assert_eq!(layout.goal.rows, PATH_ROWS as usize);
        assert!(layout.explanation.len() <= 4, "{:?}", layout.explanation);
        let inner = layout.card.width - KEEP_GOING_PADDING * 2;
        let theme = mutator_theme();
        let label_size = theme.text(theme.typography().dialogs.new_app_label);
        let words = FieldCardPurpose::Path.words();
        for key in [words.keys, words.blank, words.too_long, words.save_failed] {
            assert!(
                text_width(&font, panel_text(key), label_size) <= inner as f32,
                "{key} fits the card"
            );
        }
        for key in [words.field, words.placeholder] {
            assert!(
                text_width(&font, panel_text(key), hover_card_text_size())
                    <= layout.goal.width as f32,
                "{key} fits the field"
            );
        }
    }
}
