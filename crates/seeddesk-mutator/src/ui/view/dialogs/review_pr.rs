//! Review PR / External repository dialog. Uses New App form and archive-question palette pairs so
//! every text pair stays covered by the theme readability checker.

use super::*;
use crate::frontend::quarantine::{
    ExternalRepositories, ReviewPrChooser, ReviewPrControl, ReviewPrDialog, ReviewPrFocus,
    ReviewPrMode,
};
use crate::ui::view::panels_localization::text as panel_text;
use seeddesk_ui::appearance::metric;

const REVIEW_PR_PADDING: i32 = 24;
const REVIEW_PR_MAX_WIDTH: i32 = 600;
const REVIEW_PR_MARGIN: i32 = 24;
const REVIEW_PR_LABEL_RISE: i32 = 7;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ReviewPrLayout {
    pub(crate) card: Area,
    pub(crate) explanation: Vec<String>,
    pub(crate) title_baseline: i32,
    pub(crate) explanation_top: i32,
    pub(crate) mode_pull_request: Area,
    pub(crate) mode_external: Area,
    /// The pull request field; empty while an external repository is chosen.
    pub(crate) reference: Area,
    /// The external repository chooser and the baseline of the line under
    /// it; empty while a pull request is reviewed.
    pub(crate) repository: Area,
    pub(crate) repository_status_baseline: i32,
    pub(crate) code_model: Area,
    pub(crate) lens: Area,
    pub(crate) lens_model: Area,
    pub(crate) status_baseline: i32,
    pub(crate) start: Area,
    pub(crate) cancel: Area,
    /// The dropped-down model list, while one stands: its card and its rows
    /// by the model each offers.
    pub(crate) list: Option<(Area, Vec<(usize, Area)>)>,
}

fn field_height() -> i32 {
    metric(34)
}
fn row_height() -> i32 {
    metric(28)
}
fn mode_height() -> i32 {
    metric(30)
}

pub(crate) fn review_pr_title(mode: ReviewPrMode) -> &'static str {
    panel_text(match mode {
        ReviewPrMode::PullRequest => "quarantine.dialog.title",
        ReviewPrMode::ExternalRepository => "quarantine.dialog.external.title",
    })
}

fn mode_label(mode: ReviewPrMode) -> &'static str {
    panel_text(match mode {
        ReviewPrMode::PullRequest => "quarantine.dialog.mode.pull_request",
        ReviewPrMode::ExternalRepository => "quarantine.dialog.mode.external",
    })
}

fn repository_placeholder(dialog: &ReviewPrDialog) -> &'static str {
    panel_text(match dialog.repositories {
        ExternalRepositories::Reading => "quarantine.dialog.external.reading_short",
        ExternalRepositories::Read { .. } => "quarantine.dialog.external.none_short",
    })
}

/// The line under the repository chooser, and whether it says why a review
/// cannot start.
pub(crate) fn repository_context(dialog: &ReviewPrDialog) -> (String, bool) {
    match (&dialog.repositories, dialog.chosen_repository()) {
        (ExternalRepositories::Reading, _) => (
            panel_text("quarantine.dialog.external.reading").to_owned(),
            false,
        ),
        (_, None) => (
            panel_text("quarantine.dialog.external.none").to_owned(),
            true,
        ),
        (_, Some(choice)) => (choice.context(), choice.refusal().is_some()),
    }
}

pub(crate) fn review_pr_layout(
    font: &Font,
    dialog: &ReviewPrDialog,
    sidebar: i32,
    width: u32,
    height: u32,
) -> ReviewPrLayout {
    let theme = mutator_theme();
    let label_size = theme.text(theme.typography().dialogs.new_app_label);
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let column = (width - sidebar).max(1);
    let card_width = (column - REVIEW_PR_MARGIN * 2)
        .min(REVIEW_PR_MAX_WIDTH)
        .max(metric(280).min(width));
    let inner = (card_width - REVIEW_PR_PADDING * 2).max(1);
    let external = dialog.mode == ReviewPrMode::ExternalRepository;
    let explanation = wrap_text(
        font,
        panel_text(if external {
            "quarantine.dialog.external.explanation"
        } else {
            "quarantine.dialog.explanation"
        }),
        inner,
        label_size,
    );
    let line = metric(18);
    let mut y = REVIEW_PR_PADDING;
    let title_baseline = y + metric(22);
    y += metric(34);
    let explanation_top = y;
    y += line * explanation.len() as i32 + metric(14);
    let field = |top: i32| Area {
        x: 0,
        y: top,
        width: inner,
        height: field_height(),
    };
    let gap = metric(8);
    let half = ((inner - gap) / 2).max(1);
    let mode_pull_request = Area {
        x: 0,
        y,
        width: half,
        height: mode_height(),
    };
    let mode_external = Area {
        x: inner - half,
        ..mode_pull_request
    };
    y += mode_height() + metric(12);
    y += metric(14);
    let (reference, repository, repository_status_baseline) = if external {
        let repository = field(y);
        y += field_height();
        let baseline = y + metric(18);
        y += metric(24) + metric(26);
        (Area::default(), repository, baseline)
    } else {
        let reference = field(y);
        y += field_height() + metric(26);
        (reference, Area::default(), 0)
    };
    let code_model = field(y);
    y += field_height() + metric(12);
    let lens = Area {
        x: 0,
        y,
        width: inner,
        height: row_height(),
    };
    y += row_height() + metric(4);
    let lens_model = field(y);
    y += field_height() + metric(16);
    let status_baseline = y + metric(14);
    y += metric(24);
    let button_height = metric(34);
    let start_width = text_width(font, panel_text("quarantine.dialog.start"), label_size).ceil()
        as i32
        + metric(40);
    let cancel_width = text_width(font, panel_text("quarantine.dialog.cancel"), label_size).ceil()
        as i32
        + metric(36);
    let start = Area {
        x: inner - start_width,
        y,
        width: start_width,
        height: button_height,
    };
    let cancel = Area {
        x: start.x - metric(10) - cancel_width,
        y,
        width: cancel_width,
        height: button_height,
    };
    y += button_height + REVIEW_PR_PADDING;
    let card_height = y.min(height - REVIEW_PR_MARGIN.min(height / 8) * 2).max(1);
    let card = Area {
        x: sidebar + (column - card_width) / 2,
        y: ((height - card_height) / 2).max(0),
        width: card_width,
        height: card_height,
    };
    // A part the mode leaves off the card stays an empty area, which no
    // press reaches.
    let place = |area: Area| {
        if area == Area::default() {
            return area;
        }
        Area {
            x: area.x + card.x + REVIEW_PR_PADDING,
            y: area.y + card.y,
            ..area
        }
    };
    let code_model = place(code_model);
    let lens_model = place(lens_model);
    let repository = place(repository);
    let list = dialog.list.map(|list| {
        let anchor = match list.chooser {
            ReviewPrChooser::Code => code_model,
            ReviewPrChooser::Lens => lens_model,
            ReviewPrChooser::Repository => repository,
        };
        let indices: Vec<usize> = (0..dialog.list_len(list.chooser)).collect();
        popup_menu_layout(
            (anchor.x, anchor.y + anchor.height + 2),
            &indices,
            anchor.width,
            u32::try_from(width).unwrap_or(0),
            u32::try_from(height).unwrap_or(0),
        )
    });
    ReviewPrLayout {
        card,
        explanation,
        title_baseline: card.y + title_baseline,
        explanation_top: card.y + explanation_top,
        mode_pull_request: place(mode_pull_request),
        mode_external: place(mode_external),
        reference: place(reference),
        repository,
        repository_status_baseline: if external {
            card.y + repository_status_baseline
        } else {
            0
        },
        code_model,
        lens: place(lens),
        lens_model,
        status_baseline: card.y + status_baseline,
        start: place(start),
        cancel: place(cancel),
        list,
    }
}

pub(crate) fn review_pr_target(
    layout: &ReviewPrLayout,
    dialog: &ReviewPrDialog,
    position: (f64, f64),
) -> ClickTarget {
    let (x, y) = position;
    if let Some((_, rows)) = &layout.list {
        return ClickTarget::ReviewPr(
            popup_menu_item_at(rows.clone(), position)
                .map_or(ReviewPrControl::CloseList, ReviewPrControl::ListItem),
        );
    }
    let external = dialog.mode == ReviewPrMode::ExternalRepository;
    let control = if !layout.card.contains(x, y) {
        ReviewPrControl::Shade
    } else if layout.mode_pull_request.contains(x, y) {
        ReviewPrControl::Mode(ReviewPrMode::PullRequest)
    } else if layout.mode_external.contains(x, y) {
        ReviewPrControl::Mode(ReviewPrMode::ExternalRepository)
    } else if !external && layout.reference.contains(x, y) {
        ReviewPrControl::Reference
    } else if external && layout.repository.contains(x, y) {
        ReviewPrControl::Chooser(ReviewPrChooser::Repository)
    } else if layout.code_model.contains(x, y) {
        ReviewPrControl::Chooser(ReviewPrChooser::Code)
    } else if layout.lens.contains(x, y) {
        ReviewPrControl::Lens
    } else if dialog.lens && layout.lens_model.contains(x, y) {
        ReviewPrControl::Chooser(ReviewPrChooser::Lens)
    } else if layout.start.contains(x, y) {
        ReviewPrControl::Start
    } else if layout.cancel.contains(x, y) {
        ReviewPrControl::Cancel
    } else {
        ReviewPrControl::Card
    };
    ClickTarget::ReviewPr(control)
}

/// What a control of the card is called, as a screen reader and Copy text
/// say it.
pub(crate) fn review_pr_control_label(dialog: &ReviewPrDialog, control: ReviewPrControl) -> String {
    match control {
        ReviewPrControl::Mode(mode) => mode_label(mode).to_owned(),
        ReviewPrControl::Chooser(ReviewPrChooser::Repository) => format!(
            "{}: {}",
            panel_text("quarantine.dialog.external.repository"),
            dialog.chosen_repository().map_or_else(
                || repository_placeholder(dialog).to_owned(),
                |choice| choice.display_name()
            )
        ),
        ReviewPrControl::ListItem(index)
            if dialog
                .list
                .is_some_and(|list| list.chooser == ReviewPrChooser::Repository) =>
        {
            dialog
                .repositories
                .choices()
                .get(index)
                .map_or(String::new(), |choice| {
                    format!("{}: {}", choice.display_name(), choice.context())
                })
        }
        ReviewPrControl::Reference => panel_text("quarantine.dialog.reference").to_owned(),
        ReviewPrControl::Chooser(ReviewPrChooser::Code) => format!(
            "{}: {}",
            panel_text("quarantine.dialog.code_model"),
            dialog
                .chosen(ReviewPrChooser::Code)
                .map_or(String::new(), AgentModel::full_label)
        ),
        ReviewPrControl::Chooser(ReviewPrChooser::Lens) => format!(
            "{}: {}",
            panel_text("quarantine.dialog.lens_model"),
            dialog
                .chosen(ReviewPrChooser::Lens)
                .map_or(String::new(), AgentModel::full_label)
        ),
        ReviewPrControl::ListItem(index) => dialog
            .models
            .get(index)
            .map_or(String::new(), |model| model.full_label()),
        ReviewPrControl::Lens => panel_text("quarantine.dialog.lens").to_owned(),
        ReviewPrControl::Start => panel_text("quarantine.dialog.start").to_owned(),
        ReviewPrControl::Cancel => panel_text("quarantine.dialog.cancel").to_owned(),
        ReviewPrControl::CloseList | ReviewPrControl::Card | ReviewPrControl::Shade => {
            review_pr_title(dialog.mode).to_owned()
        }
    }
}

/// Draw the card for `dialog` over the whole window, `running` while the
/// review it started is being prepared.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_review_pr(
    canvas: &mut Canvas<'_>,
    font: &Font,
    dialog: &ReviewPrDialog,
    layout: &ReviewPrLayout,
    width: u32,
    height: u32,
    running: bool,
    caret_visible: bool,
    hovered_item: Option<usize>,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().dialogs;
    let typography = theme.typography();
    let label_size = theme.text(typography.dialogs.new_app_label);
    veil_rect(
        canvas,
        0,
        0,
        i32::try_from(width).unwrap_or(i32::MAX),
        i32::try_from(height).unwrap_or(i32::MAX),
        theme.veil(palette.archive_veil),
    );
    let card = layout.card;
    skins::on(canvas).dialog(card, &looks::dialogs::archive_card());
    let left = card.x + REVIEW_PR_PADDING;
    draw_text(
        canvas,
        font.heading(),
        left,
        layout.title_baseline,
        review_pr_title(dialog.mode),
        theme.text(typography.card.trusted_title),
        theme.color(palette.title),
    );
    let subtitle_color = theme.color(palette.subtitle);
    for (index, line) in layout.explanation.iter().enumerate() {
        draw_text(
            canvas,
            font,
            left,
            layout.explanation_top + metric(13) + index as i32 * metric(18),
            line,
            label_size,
            subtitle_color,
        );
    }
    let external = dialog.mode == ReviewPrMode::ExternalRepository;
    // The switch between a pull request and an external repository: the
    // chosen side in the Create button's colours, the other in Cancel's.
    for (mode, area) in [
        (ReviewPrMode::PullRequest, layout.mode_pull_request),
        (ReviewPrMode::ExternalRepository, layout.mode_external),
    ] {
        let chosen = dialog.mode == mode;
        if chosen && dialog.focus == ReviewPrFocus::Mode {
            skins::on(canvas).field(
                Area {
                    x: area.x - 2,
                    y: area.y - 2,
                    width: area.width + 4,
                    height: area.height + 4,
                },
                &looks::dialogs::new_app_field(true),
                State::REST.focused(true),
            );
        }
        let (look, state, color) = if chosen {
            (
                looks::dialogs::new_app_create(),
                State::REST.selected(true).disabled(running),
                theme.color(palette.new_app_create_label),
            )
        } else {
            (
                looks::dialogs::archive_answer(false),
                State::REST.disabled(running),
                theme.color(palette.archive_button_label),
            )
        };
        let label = fit_text_prefix(
            font,
            mode_label(mode),
            (area.width - metric(12)).max(1),
            label_size,
        );
        draw_skinned_button(
            canvas,
            font,
            area,
            &look,
            state,
            area.y + area.height / 2 + metric(5),
            &label,
            label_size,
            color,
        );
    }
    if external {
        render_external_repository(canvas, font, &theme, dialog, layout);
    } else {
        render_reference(canvas, font, &theme, dialog, layout, running, caret_visible);
    }
    render_chooser(
        canvas,
        font,
        &theme,
        layout.code_model,
        panel_text("quarantine.dialog.code_model"),
        dialog.chosen(ReviewPrChooser::Code),
        dialog.focus == ReviewPrFocus::CodeModel,
        true,
    );
    render_box_row(
        canvas,
        font,
        &theme,
        layout.lens,
        dialog.lens,
        dialog.focus == ReviewPrFocus::Lens,
        panel_text("quarantine.dialog.lens"),
        panel_text("quarantine.dialog.lens_note"),
    );
    render_chooser(
        canvas,
        font,
        &theme,
        layout.lens_model,
        "",
        dialog.chosen(ReviewPrChooser::Lens),
        dialog.focus == ReviewPrFocus::LensModel,
        dialog.lens,
    );
    render_status_and_answers(canvas, font, &theme, dialog, layout, running);
    render_list(canvas, font, dialog, layout, hovered_item);
}

fn render_reference(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &MutatorTheme,
    dialog: &ReviewPrDialog,
    layout: &ReviewPrLayout,
    running: bool,
    caret_visible: bool,
) {
    let palette = theme.palette();
    let typography = &theme.typography().dialogs;
    let field_size = theme.text(typography.new_app_field);
    let line_height = theme.metric(theme.spacing().dialogs.new_app_line_height);
    draw_text(
        canvas,
        font,
        layout.reference.x,
        layout.reference.y - REVIEW_PR_LABEL_RISE,
        panel_text("quarantine.dialog.reference"),
        theme.text(typography.new_app_label),
        theme.color(palette.dialogs.new_app_label),
    );
    let focused = dialog.focus == ReviewPrFocus::Reference;
    skins::on(canvas).field(
        layout.reference,
        &looks::dialogs::new_app_field(focused),
        State::REST.focused(focused),
    );
    let text_left = layout.reference.x + NEW_APP_TEXT_INSET;
    let text_room = (layout.reference.width - NEW_APP_TEXT_INSET * 2).max(1);
    let baseline = layout.reference.y + layout.reference.height / 2 + metric(5);
    if dialog.reference.text().is_empty() {
        draw_fitted_text(
            canvas,
            font,
            text_left,
            baseline,
            panel_text("quarantine.dialog.placeholder"),
            text_room,
            field_size,
            theme.color(palette.field.placeholder),
        );
    }
    crate::ui::paint::text_layout::paint_editor(
        canvas,
        font,
        &dialog.reference,
        Area {
            x: text_left,
            y: layout.reference.y + (layout.reference.height - line_height) / 2,
            width: text_room,
            height: line_height,
        },
        baseline,
        field_size,
        theme.color(palette.field.text),
        focused && caret_visible && !running,
    );
}

fn render_external_repository(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &MutatorTheme,
    dialog: &ReviewPrDialog,
    layout: &ReviewPrLayout,
) {
    let palette = &theme.palette().dialogs;
    let name = dialog.chosen_repository().map_or_else(
        || repository_placeholder(dialog).to_owned(),
        |choice| choice.display_name(),
    );
    render_choice_field(
        canvas,
        font,
        theme,
        layout.repository,
        panel_text("quarantine.dialog.external.repository"),
        &name,
        dialog.focus == ReviewPrFocus::Repository,
        !dialog.repositories.choices().is_empty(),
    );
    let (context, refused) = repository_context(dialog);
    draw_fitted_text(
        canvas,
        font,
        layout.repository.x,
        layout.repository_status_baseline,
        &context,
        layout.repository.width.max(1),
        theme.text(theme.typography().dialogs.new_app_label),
        theme.color(if refused {
            palette.new_app_error
        } else {
            palette.subtitle
        }),
    );
}

fn render_status_and_answers(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &MutatorTheme,
    dialog: &ReviewPrDialog,
    layout: &ReviewPrLayout,
    running: bool,
) {
    let palette = &theme.palette().dialogs;
    let label_size = theme.text(theme.typography().dialogs.new_app_label);
    let card = layout.card;
    let left = card.x + REVIEW_PR_PADDING;
    let status_room = (layout.cancel.x - left - metric(12)).max(1);
    let full_room = (card.width - REVIEW_PR_PADDING * 2).max(1);
    if let Some(error) = &dialog.error {
        draw_fitted_text(
            canvas,
            font,
            left,
            layout.status_baseline,
            error,
            full_room,
            label_size,
            theme.color(palette.new_app_error),
        );
    } else if running {
        draw_fitted_text(
            canvas,
            font,
            left,
            layout.status_baseline,
            panel_text(match dialog.mode {
                ReviewPrMode::ExternalRepository => "quarantine.dialog.external.running",
                ReviewPrMode::PullRequest => "quarantine.dialog.running",
            }),
            full_room,
            label_size,
            theme.color(palette.new_app_interactive_focus),
        );
    } else if dialog.models.is_empty() {
        draw_fitted_text(
            canvas,
            font,
            left,
            layout.status_baseline,
            panel_text("quarantine.dialog.error.no_models"),
            status_room,
            label_size,
            theme.color(palette.new_app_error),
        );
    }
    let ring = |canvas: &mut Canvas<'_>, area: Area, on: bool| {
        if on {
            skins::on(canvas).field(
                Area {
                    x: area.x - 2,
                    y: area.y - 2,
                    width: area.width + 4,
                    height: area.height + 4,
                },
                &looks::dialogs::new_app_field(true),
                State::REST.focused(true),
            );
        }
    };
    ring(canvas, layout.cancel, dialog.focus == ReviewPrFocus::Cancel);
    draw_skinned_button(
        canvas,
        font,
        layout.cancel,
        &looks::dialogs::archive_answer(false),
        State::REST,
        layout.cancel.y + layout.cancel.height / 2 + metric(5),
        panel_text("quarantine.dialog.cancel"),
        label_size,
        theme.color(palette.archive_button_label),
    );
    ring(canvas, layout.start, dialog.focus == ReviewPrFocus::Start);
    draw_skinned_button(
        canvas,
        font,
        layout.start,
        &looks::dialogs::new_app_create(),
        State::REST.disabled(running),
        layout.start.y + layout.start.height / 2 + metric(5),
        panel_text(if running {
            "quarantine.dialog.starting"
        } else {
            "quarantine.dialog.start"
        }),
        label_size,
        theme.color(palette.new_app_create_label),
    );
}

fn render_list(
    canvas: &mut Canvas<'_>,
    font: &Font,
    dialog: &ReviewPrDialog,
    layout: &ReviewPrLayout,
    hovered_item: Option<usize>,
) {
    let (Some((list_card, rows)), Some(list)) = (&layout.list, dialog.list) else {
        return;
    };
    {
        skins::on(canvas).menu_panel(*list_card, &looks::menu());
        let item = looks::menu_item();
        let chosen = Some(dialog.chosen_index(list.chooser));
        let lit = hovered_item.or(Some(list.highlighted));
        for &(index, area) in rows {
            let text = match list.chooser {
                ReviewPrChooser::Repository => {
                    let Some(choice) = dialog.repositories.choices().get(index) else {
                        continue;
                    };
                    format!("{} · {}", choice.display_name(), choice.context())
                }
                ReviewPrChooser::Code | ReviewPrChooser::Lens => {
                    let Some(model) = dialog.models.get(index) else {
                        continue;
                    };
                    model.full_label()
                }
            };
            skins::on(canvas).menu_item(
                area,
                &item,
                State::REST
                    .hovered(hovered_item == Some(index))
                    .selected(lit == Some(index)),
            );
            let baseline = area.y + chat_menu_text_baseline();
            if chosen == Some(index) {
                draw_text(
                    canvas,
                    font,
                    area.x + CHAT_MENU_TEXT_LEFT,
                    baseline,
                    "✓",
                    chat_menu_text_size(),
                    chat_menu_text_color(),
                );
            }
            let label_left = area.x + CHAT_MENU_TEXT_LEFT + metric(18);
            draw_fitted_text(
                canvas,
                font,
                label_left,
                baseline,
                &text,
                (area.x + area.width - label_left - CHAT_MENU_TEXT_LEFT).max(1),
                chat_menu_text_size(),
                chat_menu_text_color(),
            );
        }
    }
}

/// A model chooser: its label above it, the chosen model, and the chevron
/// saying it drops a list. A chooser that cannot be used yet — the lens's,
/// while no lens is asked for — keeps its place and reads as inactive.
#[allow(clippy::too_many_arguments)]
fn render_chooser(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &MutatorTheme,
    area: Area,
    label: &str,
    model: Option<AgentModel>,
    focused: bool,
    active: bool,
) {
    let name = model.map_or_else(
        || panel_text("quarantine.dialog.no_model").to_owned(),
        AgentModel::full_label,
    );
    render_choice_field(canvas, font, theme, area, label, &name, focused, active);
}

/// A chooser's face: its label above it, what it holds, and the chevron
/// saying it drops a list.
#[allow(clippy::too_many_arguments)]
fn render_choice_field(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &MutatorTheme,
    area: Area,
    label: &str,
    name: &str,
    focused: bool,
    active: bool,
) {
    let palette = theme.palette();
    let typography = &theme.typography().dialogs;
    if !label.is_empty() {
        draw_text(
            canvas,
            font,
            area.x,
            area.y - REVIEW_PR_LABEL_RISE,
            label,
            theme.text(typography.new_app_label),
            theme.color(palette.dialogs.new_app_label),
        );
    }
    skins::on(canvas).field(
        area,
        &looks::dialogs::new_app_field(focused && active),
        State::REST.focused(focused && active).disabled(!active),
    );
    let chevron = metric(8);
    let chevron_left = area.x + area.width - NEW_APP_TEXT_INSET - chevron;
    draw_fitted_text(
        canvas,
        font,
        area.x + NEW_APP_TEXT_INSET,
        area.y + area.height / 2 + metric(5),
        name,
        (chevron_left - area.x - NEW_APP_TEXT_INSET - 6).max(1),
        theme.text(typography.new_app_field),
        theme.color(if active {
            palette.field.text
        } else {
            palette.field.placeholder
        }),
    );
    draw_chevron(
        canvas,
        chevron_left,
        area.y + area.height / 2,
        true,
        theme.color(palette.dialogs.new_app_chevron),
        area.y,
        area.y + area.height,
    );
}

/// A box with its label and the line saying what it does.
#[allow(clippy::too_many_arguments)]
fn render_box_row(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &MutatorTheme,
    area: Area,
    on: bool,
    focused: bool,
    label: &str,
    note: &str,
) {
    let palette = &theme.palette().dialogs;
    let typography = &theme.typography().dialogs;
    let field_size = theme.text(typography.new_app_field);
    let square = new_app_interactive_box(area);
    skins::on(canvas).check_box(
        square,
        &looks::dialogs::new_app_checkbox(on, focused),
        State::REST.selected(on).focused(focused),
    );
    if on {
        draw_centered_text(
            canvas,
            font,
            square.x + square.width / 2,
            square.y + square.height - 4,
            "✓",
            theme.text(typography.new_app_tick),
            theme.color(palette.new_app_tick),
        );
    }
    let baseline = area.y + area.height / 2 + metric(5);
    let label_left = area.x + square.width + metric(10);
    let right = area.x + area.width;
    draw_fitted_text(
        canvas,
        font,
        label_left,
        baseline,
        label,
        (right - label_left).max(1),
        field_size,
        theme.color(if focused {
            palette.new_app_interactive_focus
        } else {
            palette.new_app_interactive
        }),
    );
    let note_left = label_left + text_width(font, label, field_size).ceil() as i32 + metric(10);
    if note_left < right {
        draw_fitted_text(
            canvas,
            font,
            note_left,
            baseline - 1,
            note,
            (right - note_left).max(1),
            theme.text(typography.new_app_interactive_note),
            theme.color(palette.new_app_interactive_note),
        );
    }
}
