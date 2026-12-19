use super::*;
use crate::themed;
use crate::ui::view::panels_localization::{format as panel_format, text as panel_text};

/// The limits the Subagents card offers, `None` being the provider's own
/// default. The card lays the numbers out three to a row, smallest first, and
/// Auto under them across the whole card.
pub(crate) const SUBAGENT_LIMIT_CHOICES: [Option<usize>; 10] = [
    None,
    Some(1),
    Some(2),
    Some(3),
    Some(5),
    Some(10),
    Some(20),
    Some(40),
    Some(64),
    Some(128),
];

/// How many subagents Claude Code runs at once when nothing sets
/// `CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS`, which the Auto choice says.
pub(crate) const CLAUDE_DEFAULT_SUBAGENT_LIMIT: usize = 20;

pub(super) const CARD_PADDING: i32 = 16;
/// The explanation under a section's title and the note under its choices
/// each have room for this many lines; anything longer is cut at the last.
pub(super) const DETAIL_LINES: usize = 2;
pub(super) fn grid_top(theme: &MutatorTheme) -> i32 {
    let spacing = &theme.spacing().overlays;
    theme.metric(spacing.chat_settings_title_baseline)
        + seeddesk_ui::appearance::metric(14)
        + theme.metric(spacing.chat_settings_detail_line) * 2
}
pub(super) fn plain_section_height(theme: &MutatorTheme) -> i32 {
    grid_top(theme) + CARD_PADDING - seeddesk_ui::appearance::metric(6)
}
pub(super) const CHIP_GAP: i32 = 6;
pub(super) const GRID_COLUMNS: i32 = 3;
/// The note's colour while a change is still being applied, the same amber
/// the header control's value takes meanwhile.
pub(crate) fn subagent_limit_pending_text_color() -> Color {
    themed(|palette| palette.overlays.chat_settings_pending)
}

pub(super) fn subagent_section_height(theme: &MutatorTheme, choices: bool) -> i32 {
    if !choices {
        return plain_section_height(theme);
    }
    let spacing = &theme.spacing().overlays;
    let chip_height = theme.metric(spacing.subagent_chip_height);
    let rows = (SUBAGENT_LIMIT_CHOICES.len() as i32 - 1).div_euclid(GRID_COLUMNS);
    let auto_top = grid_top(theme) + rows * (chip_height + CHIP_GAP);
    note_top(auto_top, chip_height)
        + theme.metric(spacing.chat_settings_detail_line) * DETAIL_LINES as i32
        + CARD_PADDING
}

/// Returns `(index_into_SUBAGENT_LIMIT_CHOICES, chip_area)` with Auto first (spanning the grid
/// below), then numeric choices 3 per row.
pub(super) fn subagent_section_chips(theme: &MutatorTheme, section: Area) -> Vec<(usize, Area)> {
    let chip_height = theme.metric(theme.spacing().overlays.subagent_chip_height);
    let top = grid_top(theme);
    let inner = section.width;
    let chip = (inner - CHIP_GAP * (GRID_COLUMNS - 1)) / GRID_COLUMNS;
    let rows = (SUBAGENT_LIMIT_CHOICES.len() as i32 - 1).div_euclid(GRID_COLUMNS);
    let auto_top = top + rows * (chip_height + CHIP_GAP);
    let auto = Area {
        x: section.x,
        y: section.y + auto_top,
        width: inner,
        height: chip_height,
    };
    let numbers = (1..SUBAGENT_LIMIT_CHOICES.len()).map(|index| {
        let slot = i32::try_from(index - 1).unwrap_or(i32::MAX);
        let (row, column) = (slot / GRID_COLUMNS, slot % GRID_COLUMNS);
        let x = section.x + column * (chip + CHIP_GAP);
        // The last column takes what the division left over, so the grid
        // ends exactly where the Auto chip under it does.
        let width = if column == GRID_COLUMNS - 1 {
            section.x + inner - x
        } else {
            chip
        };
        let area = Area {
            x,
            y: section.y + top + row * (chip_height + CHIP_GAP),
            width,
            height: chip_height,
        };
        (index, area)
    });
    std::iter::once((0, auto)).chain(numbers).collect()
}

fn note_top(auto_top: i32, chip_height: i32) -> i32 {
    auto_top + chip_height + seeddesk_ui::appearance::metric(14)
}

pub(crate) fn subagent_limit_value(limit: Option<usize>) -> String {
    limit.map_or_else(|| panel_text("p0776").to_owned(), |n| n.to_string())
}

pub(crate) fn subagent_limit_card_explanation(agent: ChatAgent) -> String {
    match agent {
        ChatAgent::Single { model } => panel_format("p0777", &[("value0", model.backend_label())]),
        ChatAgent::Mixed => panel_format(
            "p0778",
            &[
                ("value0", Backend::Codex.label()),
                ("value1", Backend::Claude.label()),
            ],
        ),
    }
}

pub(crate) fn subagent_limit_unavailable_explanation(agent: ChatAgent) -> String {
    match agent {
        ChatAgent::Single { model } => panel_format("p0779", &[("value0", model.backend_label())]),
        ChatAgent::Mixed => panel_text("p0780").to_owned(),
    }
}

pub(crate) fn subagent_limit_auto_caption(agent: ChatAgent) -> String {
    match agent {
        ChatAgent::Single { model } if model.backend() == Some(Backend::Claude) => panel_format(
            "p0781",
            &[(
                "CLAUDE_DEFAULT_SUBAGENT_LIMIT",
                &format!("{}", CLAUDE_DEFAULT_SUBAGENT_LIMIT),
            )],
        ),
        ChatAgent::Single { model } => panel_format("p0782", &[("value0", model.backend_label())]),
        ChatAgent::Mixed => panel_text("p0783").to_owned(),
    }
}

pub(crate) fn subagent_limit_card_note(agent: ChatAgent, applying: bool, working: bool) -> String {
    // A mixed chat never pauses the turn a model was handed: the model takes
    // a change the next time it is handed one, so nothing is ever applying.
    let ChatAgent::Single { model } = agent else {
        return if working {
            panel_text("p0784").to_owned()
        } else {
            panel_text("p0785").to_owned()
        };
    };
    let provider = model.backend_label();
    if applying {
        panel_format("p0786", &[("provider", provider)])
    } else if working {
        panel_format("p0787", &[("provider", provider)])
    } else {
        panel_format("p0788", &[("provider", provider)])
    }
}

pub(crate) fn selection_subagent_limit_explanation(choices: bool) -> &'static str {
    if choices {
        panel_text("p0789")
    } else {
        panel_text("p0790")
    }
}

pub(crate) fn selection_subagent_limit_note(applying: bool, working: bool) -> &'static str {
    if applying {
        panel_text("p0791")
    } else if working {
        panel_text("p0792")
    } else {
        panel_text("p0793")
    }
}

pub(super) fn render_subagent_section(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &MutatorTheme,
    section: Area,
    shown: &crate::ChatSettingsShown,
    chips: &[(usize, Area)],
    hovered: Option<usize>,
) {
    let palette = &theme.palette().overlays;
    let typography = &theme.typography().overlays;
    let spacing = &theme.spacing().overlays;
    let title_baseline = theme.metric(spacing.chat_settings_title_baseline);
    let detail_line = theme.metric(spacing.chat_settings_detail_line);
    let chip_text_size = theme.text(typography.subagent_chip);
    let detail_size = theme.text(typography.chat_settings_detail);
    let detail_color = theme.color(palette.chat_settings_detail);
    let chosen_detail_color = theme.color(palette.chat_settings_chosen_detail);
    let chip_label_color = theme.color(palette.chat_settings_chip_label);
    let chip_chosen_color = theme.color(palette.chat_settings_chip_chosen_label);
    let agent = shown.agent;
    let left = section.x;
    let inner = section.width;
    draw_fitted_text(
        canvas,
        font,
        left,
        section.y + title_baseline,
        panel_text("p0794"),
        inner,
        theme.text(typography.chat_settings_title),
        theme.color(palette.chat_settings_title),
    );
    let explanation = if shown.several() {
        selection_subagent_limit_explanation(!chips.is_empty()).to_owned()
    } else if chips.is_empty() {
        subagent_limit_unavailable_explanation(agent)
    } else {
        subagent_limit_card_explanation(agent)
    };
    draw_detail(
        canvas,
        font,
        theme,
        &explanation,
        left,
        section.y + title_baseline + detail_line + seeddesk_ui::appearance::metric(4),
        inner,
        detail_color,
    );
    let Some(&(_, auto)) = chips.first() else {
        return;
    };
    for &(index, area) in chips {
        let limit = SUBAGENT_LIMIT_CHOICES[index];
        // Selected chats with different limits have no chip chosen.
        let is_chosen = shown.limit == Some(limit);
        let is_hovered = hovered == Some(index);
        skins::on(canvas).button(
            area,
            &looks::overlays::subagent_chip(is_chosen, is_hovered),
            State::REST.selected(is_chosen).hovered(is_hovered),
        );
        let text = if is_chosen {
            chip_chosen_color
        } else {
            chip_label_color
        };
        let baseline = area.y + area.height / 2 + (chip_text_size * 0.36).round() as i32;
        if limit.is_some() {
            draw_centered_text(
                canvas,
                font,
                area.x + area.width / 2,
                baseline,
                &subagent_limit_value(limit),
                chip_text_size,
                text,
            );
            continue;
        }
        let name = subagent_limit_value(None);
        let name_left = area.x + CARD_PADDING - CHIP_GAP;
        draw_text(
            canvas,
            font,
            name_left,
            baseline,
            &name,
            chip_text_size,
            text,
        );
        let caption_left =
            name_left + text_width(font, &name, chip_text_size).ceil() as i32 + CHIP_GAP * 2;
        let caption = fit_text_prefix(
            font,
            &subagent_limit_auto_caption(agent),
            area.x + area.width - CARD_PADDING + CHIP_GAP - caption_left,
            detail_size,
        );
        draw_text_right_aligned(
            canvas,
            font,
            area.x + area.width - CARD_PADDING + CHIP_GAP,
            baseline,
            &caption,
            detail_size,
            if is_chosen {
                chosen_detail_color
            } else {
                detail_color
            },
        );
    }
    let divider = auto.y + auto.height + seeddesk_ui::appearance::metric(14);
    fill_rect(
        canvas,
        left,
        divider,
        inner,
        1,
        theme.color(palette.chat_settings_divider),
    );
    let applying = shown.applying;
    let note = if shown.several() {
        selection_subagent_limit_note(applying, shown.working).to_owned()
    } else {
        subagent_limit_card_note(agent, applying, shown.working)
    };
    draw_detail(
        canvas,
        font,
        theme,
        &note,
        left,
        divider + detail_line + seeddesk_ui::appearance::metric(2),
        inner,
        if applying {
            theme.color(palette.chat_settings_pending)
        } else {
            detail_color
        },
    );
}

/// Draw `text` wrapped to `width` in at most [`DETAIL_LINES`] lines, the
/// first resting on `baseline`; a longer text is cut at the end of the last.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_detail(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &MutatorTheme,
    text: &str,
    left: i32,
    baseline: i32,
    width: i32,
    color: Color,
) {
    draw_detail_lines(
        canvas,
        font,
        theme,
        text,
        left,
        baseline,
        width,
        color,
        DETAIL_LINES,
    );
}

/// [`draw_detail`] in at most `max_lines` lines.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_detail_lines(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &MutatorTheme,
    text: &str,
    left: i32,
    baseline: i32,
    width: i32,
    color: Color,
    max_lines: usize,
) {
    let size = theme.text(theme.typography().overlays.chat_settings_detail);
    let line_height = theme.metric(theme.spacing().overlays.chat_settings_detail_line);
    let lines = wrap_text(font, text, width, size);
    let shown = lines.len().min(max_lines.max(1));
    for (row, line) in lines.iter().take(shown).enumerate() {
        let line = if row + 1 == shown && lines.len() > shown {
            fit_text_prefix(
                font,
                &format!("{line} {}", lines[shown..].join(" ")),
                width,
                size,
            )
        } else {
            line.clone()
        };
        draw_text(
            canvas,
            font,
            left,
            baseline + line_height * row as i32,
            &line,
            size,
            color,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn section(theme: &MutatorTheme, inner: i32) -> Area {
        Area {
            x: 216,
            y: 118,
            width: inner,
            height: subagent_section_height(theme, true),
        }
    }

    #[test]
    fn every_choice_has_its_own_chip_inside_the_section() {
        let theme = mutator_theme();
        for inner in [268, 160] {
            let section = section(&theme, inner);
            let chips = subagent_section_chips(&theme, section);
            let mut indices = chips.iter().map(|(index, _)| *index).collect::<Vec<_>>();
            indices.sort_unstable();
            assert_eq!(
                indices,
                (0..SUBAGENT_LIMIT_CHOICES.len()).collect::<Vec<_>>()
            );
            for (index, area) in &chips {
                assert!(
                    area.x >= section.x
                        && area.y >= section.y
                        && area.x + area.width <= section.x + section.width
                        && area.y + area.height <= section.y + section.height,
                    "choice {index} lies inside the section"
                );
                for (other, next) in &chips {
                    let apart = area.x + area.width <= next.x
                        || next.x + next.width <= area.x
                        || area.y + area.height <= next.y
                        || next.y + next.height <= area.y;
                    assert!(index == other || apart, "{index} and {other} overlap");
                }
            }
            let chip = |limit: Option<usize>| {
                let index = SUBAGENT_LIMIT_CHOICES
                    .iter()
                    .position(|choice| *choice == limit)
                    .unwrap();
                chips.iter().find(|(choice, _)| *choice == index).unwrap().1
            };
            assert_eq!(chip(Some(1)).y, chip(Some(3)).y);
            assert!(chip(Some(1)).x < chip(Some(2)).x && chip(Some(2)).x < chip(Some(3)).x);
            assert!(chip(Some(5)).y > chip(Some(1)).y);
            let auto = chip(None);
            assert!(auto.y > chip(Some(128)).y);
            assert_eq!(auto.x, chip(Some(1)).x);
            assert_eq!(
                auto.x + auto.width,
                chip(Some(128)).x + chip(Some(128)).width
            );
        }
        assert!(subagent_section_height(&theme, false) < subagent_section_height(&theme, true));
    }

    /// The card says what the setting is and what choosing does now, in the
    /// provider's own name, with no internal vocabulary.
    #[test]
    fn the_card_speaks_of_the_chats_own_provider() {
        for model in [AgentModel::CodexSol, AgentModel::ClaudeOpus] {
            let agent = ChatAgent::chosen(model);
            let provider = model.backend_label();
            assert!(subagent_limit_card_explanation(agent).contains(provider));
            for (applying, working) in [(true, true), (true, false), (false, true), (false, false)]
            {
                let note = subagent_limit_card_note(agent, applying, working);
                assert!(note.contains(provider), "{note}");
                assert!(
                    !note.contains("handoff") && !note.contains("provider"),
                    "{note}"
                );
            }
            assert!(subagent_limit_card_note(agent, true, false).starts_with("Applying"));
            assert!(subagent_limit_card_note(agent, false, true).contains("pauses"));
            assert!(subagent_limit_card_note(agent, false, false).contains("next turn"));
        }
        assert_eq!(subagent_limit_value(None), "Auto");
        assert_eq!(subagent_limit_value(Some(20)), "20");
    }

    /// Every explanation, note and Auto caption the section can show fits
    /// the room it is drawn in, for every chat, including providers without
    /// subagent-limit choices: a longer one is cut off mid-sentence.
    #[test]
    fn every_wording_fits_the_card() {
        let font = crate::tests_prelude::test_font();
        let theme = mutator_theme();
        let chip_size = theme.text(theme.typography().overlays.subagent_chip);
        let detail_size = theme.text(theme.typography().overlays.chat_settings_detail);
        let inner = 268;
        let auto = subagent_section_chips(&theme, section(&theme, inner))[0].1;
        let name_left = auto.x + CARD_PADDING - CHIP_GAP;
        let caption_left = name_left
            + text_width(&font, &subagent_limit_value(None), chip_size).ceil() as i32
            + CHIP_GAP * 2;
        let caption_room = auto.x + auto.width - CARD_PADDING + CHIP_GAP - caption_left;
        for agent in [
            ChatAgent::chosen(AgentModel::CodexSol),
            ChatAgent::chosen(AgentModel::ClaudeOpus),
            ChatAgent::chosen(AgentModel::GeminiNeon),
            ChatAgent::chosen(AgentModel::CursorGrok),
            ChatAgent::Mixed,
        ] {
            let mut details = vec![
                subagent_limit_card_explanation(agent),
                subagent_limit_unavailable_explanation(agent),
            ];
            for (applying, working) in [(true, true), (true, false), (false, true), (false, false)]
            {
                details.push(subagent_limit_card_note(agent, applying, working));
            }
            for detail in details {
                let lines = wrap_text(&font, &detail, inner, detail_size);
                assert!(lines.len() <= DETAIL_LINES, "{detail:?} wraps to {lines:?}");
            }
            let caption = subagent_limit_auto_caption(agent);
            assert!(
                text_width(&font, &caption, detail_size) <= caption_room as f32,
                "{caption:?} is wider than the Auto chip leaves it"
            );
        }
    }

    #[test]
    fn every_selection_wording_fits_the_card() {
        let font = crate::tests_prelude::test_font();
        let theme = mutator_theme();
        let detail_size = theme.text(theme.typography().overlays.chat_settings_detail);
        let mut details = vec![
            selection_subagent_limit_explanation(true),
            selection_subagent_limit_explanation(false),
        ];
        for (applying, working) in [(true, true), (true, false), (false, true), (false, false)] {
            details.push(selection_subagent_limit_note(applying, working));
        }
        for detail in details {
            let lines = wrap_text(&font, detail, 268, detail_size);
            assert!(lines.len() <= DETAIL_LINES, "{detail:?} wraps to {lines:?}");
        }
    }

    /// A mixed chat's card names the models the limit binds, and its note
    /// says the change waits for the next turn handed out rather than
    /// promising a pause the chat never makes.
    #[test]
    fn a_mixed_chats_card_speaks_of_its_next_handed_turn() {
        let explanation = subagent_limit_card_explanation(ChatAgent::Mixed);
        assert!(
            explanation.contains(Backend::Codex.label()),
            "{explanation}"
        );
        assert!(
            explanation.contains(Backend::Claude.label()),
            "{explanation}"
        );
        for (applying, working) in [(true, true), (true, false), (false, true), (false, false)] {
            let note = subagent_limit_card_note(ChatAgent::Mixed, applying, working);
            assert!(note.contains("hand a model"), "{note}");
            assert!(
                !note.contains("handoff") && !note.contains("provider") && !note.contains("pause"),
                "{note}"
            );
        }
        assert!(subagent_limit_card_note(ChatAgent::Mixed, false, true).contains("keeps its limit"));
        assert_eq!(
            subagent_limit_auto_caption(ChatAgent::Mixed),
            "Each model's own default"
        );
    }
}
