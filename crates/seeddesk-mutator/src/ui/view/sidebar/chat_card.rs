//! Hover card mirroring chat_glyphs.rs signs as an in-place legend for the compact sidebar row.
//! Delays on CHAT_ROW_CARD_DELAY so a travelling pointer raises nothing, then aligns beside the
//! sidebar.

use super::*;

pub(crate) const CHAT_ROW_CARD_DELAY: Duration = Duration::from_millis(550);
const CHAT_ROW_CARD_MAX_WIDTH: i32 = 360;
const CHAT_ROW_CARD_GAP: i32 = 8;
const CHAT_ROW_CARD_MARGIN: i32 = 8;
const CHAT_ROW_CARD_SIGN_GAP: i32 = 6;
const CHAT_ROW_CARD_FACT_LINES: usize = 3;
const CHAT_ROW_CARD_TITLE_LINES: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ChatFactSign {
    Status(Color),
    /// The hollow ring of a chat that is not counted as waiting.
    Excused(Color),
    Attention(Color),
    Merge(ChatMergeIndicator),
    Model(Color),
    Glyph(ChatGlyph),
    Plan(f32),
    Disk,
    Spend,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChatFact {
    pub(crate) sign: ChatFactSign,
    pub(crate) text: String,
}

impl ChatGlyph {
    pub(crate) fn description(self) -> String {
        match self {
            Self::HighPriority => {
                text("Priority chat: its gates, tests and guests start first").to_owned()
            }
            Self::SideQueue => text("Side queue: about half of the test workers").to_owned(),
            // The three facts a chat's row also names in a word lead with
            // that word, so the card and the row's suffix never disagree.
            Self::Coordinator => text("fact.coordinator").to_owned(),
            Self::TakenOver => text("fact.yours").to_owned(),
            Self::AutoMerge => text("fact.auto_merge").to_owned(),
            Self::Gate => text("Its gate is running").to_owned(),
            Self::FlakeGate {
                tests_done,
                tests_total,
            } => format_message(
                "fact.flake",
                &[
                    ("done", &tests_done.to_string()),
                    ("total", &tests_total.to_string()),
                ],
            ),
            Self::FlakeGateOwed => {
                text("Its changed tests still owe the Flake Gate before its gate can run")
                    .to_owned()
            }
            Self::FocusedCommand => text("A focused command is running for it").to_owned(),
            Self::Done { landed: true } => text("Done: its task is finished").to_owned(),
            Self::Done { landed: false } => {
                text("Done once its work lands: its task is finished").to_owned()
            }
            Self::VmLab => text("It holds a VM lab you granted").to_owned(),
            Self::WindowControl { .. } => {
                text("It controls windows you shared with it; their frames wear this colour")
                    .to_owned()
            }
            Self::Quarantine => {
                crate::ui::view::panels_localization::text("quarantine.fact.badge").to_owned()
            }
        }
    }
}

impl ChatLeadingIndicator {
    /// Returns the card's first-line leading-mark fact, or None for the ordinary status disc since
    /// the status line already covers it.
    fn fact(self, entry: &ChatEntry, status: Color) -> Option<ChatFact> {
        let theme = mutator_theme();
        let (sign, text) = match self {
            Self::PendingConfirmation => (
                ChatFactSign::Attention(theme.color(theme.palette().sidebar.pending_confirmation)),
                text(
                    if entry.awaits_trusted_decision() || entry.awaits_window_control_confirmation()
                    {
                        "A card in this chat is waiting for your press"
                    } else if entry.awaits_person_question() {
                        "A card in this chat is waiting for your answer"
                    } else {
                        "A card in this chat is waiting for your press"
                    },
                )
                .to_owned(),
            ),
            Self::ArchivedWorkspaceWarning => (
                ChatFactSign::Attention(
                    theme.color(theme.palette().sidebar.archived_workspace_warning),
                ),
                text("Archived, and its workspace is still on disk").to_owned(),
            ),
            Self::CandidateAdvisory => (
                ChatFactSign::Attention(gate_warning_accent_color()),
                entry.candidate_advisory().map_or_else(
                    || {
                        text("Its accepted version has an advisory to read before you take it")
                            .to_owned()
                    },
                    str::to_owned,
                ),
            ),
            Self::Excused => (
                ChatFactSign::Excused(status),
                text("Not counted as waiting for you").to_owned(),
            ),
            Self::Status => return None,
        };
        Some(ChatFact { sign, text })
    }
}

pub(crate) fn chat_row_facts(
    entry: &ChatEntry,
    tree_spend: Option<&TreeSpend>,
    merge: Option<ChatMergeIndicator>,
    leading: ChatLeadingIndicator,
    now_unix_ms: u64,
    plan: Option<&crate::plan::PlanSummary>,
) -> Vec<ChatFact> {
    let (status_text, status) = entry.status_line(now_unix_ms);
    let mut facts: Vec<ChatFact> = leading.fact(entry, status).into_iter().collect();
    facts.push(ChatFact {
        sign: ChatFactSign::Status(status),
        text: status_text,
    });
    if let Some(gate) = chat_gate_glyph(entry) {
        let text = match (gate, entry.chat.done.as_ref()) {
            (ChatGlyph::Done { .. }, Some(done)) => {
                crate::localization::done_fact(done, now_unix_ms)
            }
            _ => gate.description(),
        };
        facts.push(ChatFact {
            sign: ChatFactSign::Glyph(gate),
            text,
        });
    }
    if let Some(merge) = merge {
        facts.push(ChatFact {
            sign: ChatFactSign::Merge(merge),
            text: merge.description().to_owned(),
        });
    }
    facts.push(ChatFact {
        sign: ChatFactSign::Model(entry.chat.agent.accent()),
        text: entry.chat.agent.full_label(),
    });
    // A chat on a security model keeps it whatever access later does, and
    // says beside it what that means: it waits rather than move on.
    if let ChatAgent::Single { model } = entry.chat.agent {
        if let Some(offering) = model.security_offering() {
            facts.push(ChatFact {
                sign: ChatFactSign::Model(crate::security_color(offering)),
                text: crate::security_chat_fact(offering).to_owned(),
            });
        }
    }
    facts.extend(
        chat_row_glyphs(entry, merge)
            .into_iter()
            .map(|glyph| ChatFact {
                sign: ChatFactSign::Glyph(glyph),
                text: glyph.description(),
            }),
    );
    if let Some(plan) = plan.filter(|plan| plan.total > 0) {
        facts.push(ChatFact {
            sign: ChatFactSign::Plan(plan_progress_share(plan)),
            text: format_message(
                "fact.plan",
                &[("summary", &crate::plan_summary_label(plan))],
            ),
        });
    }
    // A chat whose person keeps its worktree on Archive says so beside what
    // that worktree takes, because that disk is what the choice keeps.
    let storage = entry.shared.storage.label();
    let text = match (storage, entry.chat.keep_worktree) {
        (Some(storage), false) => Some(format_message("fact.storage", &[("storage", &storage)])),
        (Some(storage), true) => Some(format_message(
            "fact.storage.kept",
            &[("storage", &storage)],
        )),
        (None, true) => Some(text("fact.worktree.kept").to_owned()),
        (None, false) => None,
    };
    if let Some(text) = text {
        facts.push(ChatFact {
            sign: ChatFactSign::Disk,
            text,
        });
    }
    if let Some(text) = chat_spend_fact(entry, tree_spend) {
        facts.push(ChatFact {
            sign: ChatFactSign::Spend,
            text,
        });
    }
    facts
}

/// Returns the card's cost fact, or None if no cost is reported.
/// Coordinator figures match the row's whole-tree total while noting the coordinator's own spend so
/// it is not misread.
fn chat_spend_fact(entry: &ChatEntry, tree_spend: Option<&TreeSpend>) -> Option<String> {
    let Some(tree) = tree_spend.filter(|tree| tree.chats_below > 0) else {
        if entry.chat.spend_availability.unreadable() {
            return Some(text("Recorded cost unreadable").to_owned());
        }
        return entry
            .chat
            .spend
            .label()
            .map(|spend| format_message("fact.spend", &[("spend", &spend)]));
    };
    let total = tree.label()?;
    let own = entry
        .chat
        .spend_availability
        .label(&entry.chat.spend)
        .unwrap_or_else(|| text("none").to_owned());
    Some(plural_message(
        "fact.tree_spend",
        tree.chats_below as u64,
        &[
            ("total", &total),
            ("count", &tree.chats_below.to_string()),
            ("own", &own),
        ],
    ))
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChatRowCardLayout {
    pub(crate) card: Area,
    pub(crate) title: Vec<String>,
    pub(crate) facts: Vec<(ChatFactSign, Vec<String>, i32)>,
}

pub(crate) fn chat_row_card_layout(
    font: &Font,
    sidebar: i32,
    width: u32,
    height: u32,
    row: Area,
    title: &str,
    facts: &[ChatFact],
) -> ChatRowCardLayout {
    let theme = mutator_theme();
    let sidebar_spacing = &theme.spacing().sidebar;
    let menu_spacing = &theme.spacing().menu;
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let size = theme.text(theme.typography().menu.hover_card);
    let title_size = theme.text(theme.typography().sidebar.chat_row_card_title);
    let title_height = theme.metric(sidebar_spacing.chat_row_card_title_height);
    let title_gap = theme.metric(sidebar_spacing.chat_row_card_title_gap);
    let fact_gap = theme.metric(sidebar_spacing.chat_row_card_fact_gap);
    let line_height = theme.metric(menu_spacing.hover_card_line_height);
    let indent = theme.metric(sidebar_spacing.chat_row_card_sign_column) + CHAT_ROW_CARD_SIGN_GAP;
    let widest = facts
        .iter()
        .map(|fact| indent + text_width(font, &fact.text, size).ceil() as i32)
        .chain(std::iter::once(
            text_width(font, title, title_size).ceil() as i32
        ))
        .max()
        .unwrap_or(0);
    let card_width = (widest + HOVER_CARD_PADDING * 2)
        .min(CHAT_ROW_CARD_MAX_WIDTH)
        .min(width - CHAT_ROW_CARD_MARGIN * 2)
        .max(HOVER_CARD_PADDING * 2 + indent + 2);
    let inner = card_width - HOVER_CARD_PADDING * 2;
    let wrapped = |text: &str, room: i32, size: f32, most: usize| {
        let mut lines = wrap_text(font, text, room.max(1), size);
        if lines.len() > most {
            lines.truncate(most);
            if let Some(last) = lines.last_mut() {
                *last = fit_text_prefix(font, &format!("{last} …"), room.max(1), size);
            }
        }
        if lines.is_empty() {
            lines.push(String::new());
        }
        lines
    };
    let title_lines = wrapped(title, inner, title_size, CHAT_ROW_CARD_TITLE_LINES);
    let mut y = HOVER_CARD_PADDING
        + i32::try_from(title_lines.len()).unwrap_or(1) * title_height
        + title_gap;
    let mut laid = Vec::with_capacity(facts.len());
    for fact in facts {
        let lines = wrapped(&fact.text, inner - indent, size, CHAT_ROW_CARD_FACT_LINES);
        laid.push((fact.sign, lines.clone(), y + line_height / 2));
        y += i32::try_from(lines.len()).unwrap_or(1) * line_height + fact_gap;
    }
    let card_height = y - fact_gap + HOVER_CARD_PADDING;
    let card = Area {
        x: (sidebar + CHAT_ROW_CARD_GAP)
            .min(width - CHAT_ROW_CARD_MARGIN - card_width)
            .max(CHAT_ROW_CARD_MARGIN),
        y: (row.y + row.height / 2 - card_height / 2)
            .min(height - CHAT_ROW_CARD_MARGIN - card_height)
            .max(CHAT_ROW_CARD_MARGIN),
        width: card_width,
        height: card_height,
    };
    for fact in &mut laid {
        fact.2 += card.y;
    }
    ChatRowCardLayout {
        card,
        title: title_lines,
        facts: laid,
    }
}

pub(in crate::ui::view) fn render_chat_row_card(
    canvas: &mut Canvas<'_>,
    font: &Font,
    width: u32,
    height: u32,
    view: &MutatorView,
    index: usize,
    row: Area,
) {
    let Some(entry) = view.chats.get(index) else {
        return;
    };
    let theme = mutator_theme();
    let sidebar_spacing = &theme.spacing().sidebar;
    let menu_spacing = &theme.spacing().menu;
    let merge = chat_row_merge_indicator(view, entry);
    let facts = chat_row_facts(
        entry,
        view.tree_spends
            .clone()
            .unwrap_or_else(|| std::sync::Arc::new(tree_spends(view.chats)))
            .get(&index),
        merge,
        chat_row_leading_indicator(view, entry),
        view.now_unix_ms,
        chat_plan_summary(&|identity| view.chat_by_identity(identity), entry).as_ref(),
    );
    let layout = chat_row_card_layout(
        font,
        view.sidebar_width,
        width,
        height,
        row,
        &entry.chat.title(),
        &facts,
    );
    let card = layout.card;
    skins::on(canvas).menu_panel(card, &looks::menu());
    let left = card.x + HOVER_CARD_PADDING;
    let title_height = theme.metric(sidebar_spacing.chat_row_card_title_height);
    let heading_baseline = theme.metric(menu_spacing.hover_card_heading_baseline);
    let title_size = theme.text(theme.typography().sidebar.chat_row_card_title);
    let title_color = theme.color(theme.palette().sidebar.chat_row_card_title);
    for (line, text) in layout.title.iter().enumerate() {
        draw_text(
            canvas,
            font,
            left,
            card.y
                + HOVER_CARD_PADDING
                + i32::try_from(line).unwrap_or(0) * title_height
                + heading_baseline
                + 2,
            text,
            title_size,
            title_color,
        );
    }
    let sign_column = theme.metric(sidebar_spacing.chat_row_card_sign_column);
    let line_height = theme.metric(menu_spacing.hover_card_line_height);
    let text_baseline = theme.metric(menu_spacing.hover_card_text_baseline);
    let hover_text_size = theme.text(theme.typography().menu.hover_card);
    let hover_text_color = theme.color(theme.palette().menu.hover_card_text);
    let text_left = left + sign_column + CHAT_ROW_CARD_SIGN_GAP;
    for (sign, lines, middle) in &layout.facts {
        render_chat_fact_sign(canvas, font, &theme, (left, *middle), *sign);
        for (at, text) in lines.iter().enumerate() {
            draw_text(
                canvas,
                font,
                text_left,
                middle - line_height / 2
                    + i32::try_from(at).unwrap_or(0) * line_height
                    + text_baseline,
                text,
                hover_text_size,
                hover_text_color,
            );
        }
    }
}

fn render_chat_fact_sign(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &crate::MutatorTheme,
    (left, middle): (i32, i32),
    sign: ChatFactSign,
) {
    let sidebar_shape = &theme.shape().sidebar;
    let sidebar_palette = &theme.palette().sidebar;
    let menu_fill = theme.color(theme.palette().menu.fill);
    let column = theme.metric(theme.spacing().sidebar.chat_row_card_sign_column);
    let center = left + column / 2;
    match sign {
        ChatFactSign::Status(color) => {
            rounded_rect(
                canvas,
                center - 4,
                middle - 4,
                9,
                9,
                sidebar_shape.status_disc,
                color,
            );
        }
        ChatFactSign::Excused(color) => {
            let radius = sidebar_shape.status_disc;
            rounded_rect(
                canvas,
                center - 4,
                middle - 4,
                9,
                9,
                radius,
                mix_color(color, menu_fill, 0.4),
            );
            rounded_rect(canvas, center - 2, middle - 2, 5, 5, radius - 2, menu_fill);
        }
        ChatFactSign::Attention(color) => {
            render_chat_attention_sign(canvas, (center as f32 + 0.5, middle as f32 + 0.5), color);
        }
        ChatFactSign::Merge(indicator) => {
            render_chat_merge_badge(
                canvas,
                font,
                center - CHAT_MERGE_DISC_SIZE / 2,
                middle - CHAT_MERGE_DISC_SIZE / 2,
                indicator,
            );
        }
        ChatFactSign::Model(color) => {
            rounded_rect(
                canvas,
                center - 5,
                middle - 5,
                11,
                11,
                sidebar_shape.model_sign,
                color,
            );
        }
        ChatFactSign::Glyph(glyph) => {
            let row_top = middle - CHAT_GLYPH_TOP - chat_glyph_size() / 2;
            glyph.paint(canvas, center - glyph.width() / 2, row_top, menu_fill);
        }
        ChatFactSign::Plan(share) => {
            fill_rect(
                canvas,
                center - 6,
                middle - 1,
                12,
                3,
                theme.color(sidebar_palette.flake_gate_track),
            );
            let filled = (12.0 * share.clamp(0.0, 1.0)).round() as i32;
            if filled > 0 {
                fill_rect(canvas, center - 6, middle - 1, filled, 3, canon_color());
            }
        }
        ChatFactSign::Disk => {
            rounded_rect(
                canvas,
                center - 6,
                middle - 5,
                12,
                10,
                sidebar_shape.disk_sign,
                theme.color(sidebar_palette.chat_figures),
            );
            fill_rect(canvas, center - 4, middle - 1, 8, 2, menu_fill);
            fill_rect(canvas, center + 2, middle + 2, 2, 1, menu_fill);
        }
        ChatFactSign::Spend => {
            draw_centered_text(
                canvas,
                font,
                center,
                middle + 5,
                "$",
                theme.text(theme.typography().menu.hover_card),
                theme.color(sidebar_palette.chat_figures),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    fn facts(count: usize) -> Vec<ChatFact> {
        (0..count)
            .map(|index| ChatFact {
                sign: ChatFactSign::Glyph(ChatGlyph::Coordinator),
                text: format!("fact {index} says something the row says in a glyph"),
            })
            .collect()
    }

    #[test]
    fn the_card_stands_beside_the_sidebar_level_with_its_row_and_inside_the_window() {
        let font = test_font();
        let row = Area {
            x: SIDEBAR_PADDING,
            y: 300,
            width: 200,
            height: chat_row_height(),
        };
        let layout = chat_row_card_layout(&font, 230, 900, 700, row, "A title", &facts(4));
        assert!(
            layout.card.x >= 230 + CHAT_ROW_CARD_GAP,
            "clear of the sidebar"
        );
        let middle = layout.card.y + layout.card.height / 2;
        assert!(
            (middle - (row.y + row.height / 2)).abs() <= 1,
            "level with the row that raised it"
        );
        for (top, window) in [(0, 700), (690, 700), (300, 120)] {
            let row = Area { y: top, ..row };
            let layout = chat_row_card_layout(&font, 230, 900, window, row, "A title", &facts(6));
            assert!(layout.card.y >= CHAT_ROW_CARD_MARGIN);
            assert!(
                layout.card.y + layout.card.height <= window as i32 - CHAT_ROW_CARD_MARGIN
                    || layout.card.y == CHAT_ROW_CARD_MARGIN,
                "carried back inside a window {window} tall: {layout:?}"
            );
        }
        // A window narrower than the sidebar and the card together still
        // shows the card whole, over the sidebar if it must.
        let layout = chat_row_card_layout(&font, 230, 400, 700, row, "A title", &facts(2));
        assert!(layout.card.x + layout.card.width <= 400 - CHAT_ROW_CARD_MARGIN);
    }

    #[test]
    fn a_long_fact_wraps_inside_the_card_rather_than_running_off_it() {
        let font = test_font();
        let long = vec![ChatFact {
            sign: ChatFactSign::Status(Color(1, 2, 3)),
            text: "Gate running · 12 of 40 jobs · about 4 min left · 1 check failed so far, \
                   the rest still finishing"
                .to_owned(),
        }];
        let row = Area {
            x: 0,
            y: 200,
            width: 200,
            height: chat_row_height(),
        };
        let layout = chat_row_card_layout(&font, 230, 900, 700, row, "Title", &long);
        assert!(layout.card.width <= CHAT_ROW_CARD_MAX_WIDTH);
        let lines = &layout.facts[0].1;
        assert!(lines.len() > 1, "{lines:?}");
        let room = layout.card.width
            - HOVER_CARD_PADDING * 2
            - themed_metric(|spacing| spacing.sidebar.chat_row_card_sign_column)
            - CHAT_ROW_CARD_SIGN_GAP;
        for line in lines {
            assert!(text_width(&font, line, hover_card_text_size()).ceil() as i32 <= room);
        }
        let last = layout.facts.last().unwrap();
        assert!(
            last.2 + hover_card_line_height() * (last.1.len() as i32) / 2
                <= layout.card.y + layout.card.height,
            "every line is inside the card"
        );
    }
}
