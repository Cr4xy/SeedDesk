use super::{style::*, support::*};
use crate::ui::skins::{self, looks};
use seeddesk_ui::appearance::skin::State;

pub(crate) struct PreparedModelLine {
    pub(crate) fewer: Area,
    pub(crate) more: Area,
    pub(crate) count: Area,
    /// Account selector between name and stepper; every line reserves this column whenever any line
    /// offers one so steppers stay vertically aligned.
    pub(crate) account: Option<Area>,
    /// Model name bounds; narrow windows truncate the beginning of the name rather than the
    /// stepper, which cannot be guessed.
    pub(crate) name_right: i32,
    pub(crate) name_limit: i32,
    pub(crate) baseline: i32,
}

/// Layout for the prepared-opening block; right-aligned to the message bubbles above it rather than
/// the full conversation.
pub(crate) struct PreparedLine {
    pub(crate) models: Vec<PreparedModelLine>,
    /// Sends the opening, as Enter in an empty message field does.
    pub(crate) start: Area,
    pub(crate) add: Area,
    pub(crate) text_right: i32,
    pub(crate) text_limit: i32,
    pub(crate) baseline: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreparedControl {
    Step { line: usize, step: StartsStep },
    Account { line: usize },
    Start,
    AddModel,
}

/// Hit-tests interactive controls in the prepared block, returning `None` on non-interactive parts
/// (model name, count text, hint sentence, or padding).
pub(crate) fn prepared_control_at(
    sidebar: i32,
    width: i32,
    top: i32,
    models: usize,
    accounts: &[bool],
    x: f64,
    y: f64,
) -> Option<PreparedControl> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let layout = prepared_line_layout(sidebar, width, top, models, accounts.contains(&true));
    for (line, model) in layout.models.iter().enumerate() {
        if accounts.get(line) == Some(&true)
            && model.account.is_some_and(|area| area.contains(x, y))
        {
            return Some(PreparedControl::Account { line });
        }
        if model.fewer.contains(x, y) {
            return Some(PreparedControl::Step {
                line,
                step: StartsStep::Fewer,
            });
        }
        if model.more.contains(x, y) {
            return Some(PreparedControl::Step {
                line,
                step: StartsStep::More,
            });
        }
    }
    if layout.start.contains(x, y) {
        return Some(PreparedControl::Start);
    }
    layout
        .add
        .contains(x, y)
        .then_some(PreparedControl::AddModel)
}

pub(crate) fn prepared_control_area(
    sidebar: i32,
    width: i32,
    top: i32,
    models: usize,
    accounts: &[bool],
    control: PreparedControl,
) -> Option<Area> {
    let layout = prepared_line_layout(sidebar, width, top, models, accounts.contains(&true));
    match control {
        PreparedControl::Step { line, step } => {
            let model = layout.models.get(line)?;
            Some(match step {
                StartsStep::Fewer => model.fewer,
                StartsStep::More => model.more,
            })
        }
        PreparedControl::Account { line } => {
            (accounts.get(line) == Some(&true)).then_some(())?;
            layout.models.get(line)?.account
        }
        PreparedControl::Start => Some(layout.start),
        PreparedControl::AddModel => Some(layout.add),
    }
}

/// Computes prepared-block layout; `accounts` reserves an account-control column only when present,
/// leaving layout unchanged otherwise.
pub(crate) fn prepared_line_layout(
    sidebar: i32,
    width: i32,
    y: i32,
    models: usize,
    accounts: bool,
) -> PreparedLine {
    let theme = mutator_theme();
    let spacing = &theme.spacing().transcript;
    let line_height = theme.metric(spacing.message_line_height);
    let count_width = theme.metric(spacing.prepared_starts_count_width);
    let account_width = theme.metric(spacing.prepared_account_width);
    let add_width = theme.metric(spacing.prepared_fleet_add_width);
    let right = width - 34;
    // Buttons center on their sign (~1/4 size above baseline) rather than the line box, otherwise
    // the sign sits visually low.
    let line_baseline =
        |line: i32| y + PREPARED_HINT_TOP_GAP + line_height.saturating_mul(line) + 16;
    let button_top =
        |baseline: i32| baseline - PREPARED_STARTS_SIGN_RISE - PREPARED_STARTS_BUTTON_SIZE / 2;
    let models = (0..i32::try_from(models).unwrap_or(i32::MAX))
        .map(|line| {
            let baseline = line_baseline(line);
            let top = button_top(baseline);
            let button = |x| Area {
                x,
                y: top,
                width: PREPARED_STARTS_BUTTON_SIZE,
                height: PREPARED_STARTS_BUTTON_SIZE,
            };
            let more = button(right - PREPARED_STARTS_BUTTON_SIZE);
            let count = Area {
                x: more.x - count_width,
                y: top,
                width: count_width,
                height: PREPARED_STARTS_BUTTON_SIZE,
            };
            let fewer = button(count.x - PREPARED_STARTS_BUTTON_SIZE);
            let account = accounts.then(|| Area {
                x: fewer.x - PREPARED_STARTS_GAP - account_width,
                y: top,
                width: account_width,
                height: PREPARED_STARTS_BUTTON_SIZE,
            });
            let name_right = account.map_or(fewer.x, |account| account.x) - PREPARED_STARTS_GAP;
            PreparedModelLine {
                fewer,
                more,
                count,
                account,
                name_right,
                name_limit: name_right.saturating_sub(sidebar + 34).max(1),
                baseline,
            }
        })
        .collect::<Vec<_>>();
    let baseline = line_baseline(i32::try_from(models.len()).unwrap_or(i32::MAX));
    let add = Area {
        x: right - add_width,
        y: button_top(baseline),
        width: add_width,
        height: PREPARED_STARTS_BUTTON_SIZE,
    };
    // Stepping a model down to no chats takes its line away and brings this
    // one up under the pointer, so Start keeps clear of the steppers' column.
    let steppers = right - PREPARED_STARTS_BUTTON_SIZE * 2 - count_width;
    let start = Area {
        x: add.x.min(steppers) - PREPARED_STARTS_GAP - add_width,
        ..add
    };
    let text_right = start.x - PREPARED_STARTS_GAP;
    PreparedLine {
        models,
        start,
        add,
        text_right,
        text_limit: text_right.saturating_sub(sidebar + 34).max(1),
        baseline,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreparedAccountOffer {
    pub(crate) model: AgentModel,
    pub(crate) provider: crate::AccountProvider,
    pub(crate) label: String,
}

/// Offers an account picker only when a non-mixed model's provider has multiple eligible accounts
/// (mixed lines route turn-by-turn).
/// Removed or paused selections fall back to reading Auto, matching where the chat will actually
/// start.
pub(crate) fn prepared_account_offers(
    chat: &Chat,
    accounts: &crate::AccountPanels,
) -> Vec<Option<PreparedAccountOffer>> {
    let fleet = chat.fleet_to_send();
    (0..fleet.models())
        .map(|line| {
            let model = fleet.line_agent(line, chat.agent)?.model()?;
            let provider = crate::AccountProvider::of(model.backend()?)?;
            let listed = &accounts.get(provider).accounts;
            if listed
                .accounts
                .iter()
                .filter(|account| account.enabled)
                .count()
                < 2
            {
                return None;
            }
            let label = chat
                .start_accounts
                .account(model)
                .and_then(|id| listed.account(id))
                .filter(|account| account.enabled)
                .map_or(prepared_account_auto_label(), |account| {
                    account.display_name()
                })
                .to_owned();
            Some(PreparedAccountOffer {
                model,
                provider,
                label,
            })
        })
        .collect()
}

/// Account dropdown rows: `None` (Auto) first, followed by eligible accounts in Settings order
/// using their Settings display names.
pub(crate) fn prepared_account_choices(
    listed: &crate::ProviderAccounts,
) -> Vec<(Option<String>, String)> {
    std::iter::once((None, prepared_account_auto_label().to_owned()))
        .chain(
            listed
                .accounts
                .iter()
                .filter(|account| account.enabled)
                .map(|account| (Some(account.id.clone()), account.display_name().to_owned())),
        )
        .collect()
}

/// Draw the block that stands under a chat's prepared messages, where the
/// answer to them will stand: which models the opening is set to start chats
/// on, which account each starts them on where there is a choice, how many
/// each takes, and how they are sent.
///
/// Each model line names its model in that model's own color, so a task
/// standing ready on three of them reads as three at a glance. A stepper's two
/// buttons keep their fill at the ends of their range and lose only the
/// contrast of the sign in them, because a control that cannot act must not
/// look as though it can — and one that disappeared would leave the count
/// looking like something that had stopped being a control. The button that
/// adds a model is drawn the same way for the same reason.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_prepared_hint(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    width: i32,
    font: &Font,
    y: i32,
    chat: &Chat,
    accounts: &[Option<PreparedAccountOffer>],
    clip_top: i32,
    clip_bottom: i32,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().transcript;
    let text_size = theme.text(theme.typography().transcript.block_text);
    let button_color = theme.color(palette.small_control);
    let text_color = theme.color(palette.small_control_text);
    let spent_color = theme.color(palette.small_control_spent);
    let chevron_width = theme.metric(theme.spacing().transcript.prepared_account_chevron_width);
    let agent = chat.agent;
    let fleet = chat.fleet_to_send();
    let layout = prepared_line_layout(
        sidebar,
        width,
        y,
        fleet.models(),
        accounts.iter().any(Option::is_some),
    );
    let centered = |text: &str, area: Area| {
        area.x + ((area.width as f32 - text_width(font, text, text_size)) / 2.0).round() as i32
    };
    // A pane answers none of the opening's controls, so they stand there
    // dimmed, as a step that is not offered does: the counts still read.
    let in_pane = transcript_in_pane();
    let pill = |canvas: &mut Canvas<'_>, area: Area, text: &str, offered: bool| {
        let offered = offered && !in_pane;
        skins::on(canvas).rows(clip_top, clip_bottom).button(
            area,
            &looks::transcript::small_control(button_color),
            State::REST.disabled(!offered),
        );
        draw_text_clipped(
            canvas,
            font,
            centered(text, area),
            area.y + PREPARED_STARTS_SIGN_RISE + PREPARED_STARTS_BUTTON_SIZE / 2,
            text,
            text_size,
            if offered { text_color } else { spent_color },
            clip_top,
            clip_bottom,
        );
    };
    for (line, model) in layout.models.iter().enumerate() {
        let Some(chats) = fleet.line_chats(line) else {
            continue;
        };
        let line_agent = fleet.line_agent(line, agent).unwrap_or(agent);
        let name = fit_text_prefix(font, &line_agent.full_label(), model.name_limit, text_size);
        let name_width = text_width(font, &name, text_size).ceil() as i32;
        draw_text_clipped(
            canvas,
            font,
            model.name_right - name_width,
            model.baseline,
            &name,
            text_size,
            line_agent.accent(),
            clip_top,
            clip_bottom,
        );
        pill(
            canvas,
            model.fewer,
            "\u{2212}",
            fleet.step_is_offered(line, StartsStep::Fewer),
        );
        pill(
            canvas,
            model.more,
            "+",
            fleet.step_is_offered(line, StartsStep::More),
        );
        let count = starts_label(chats);
        draw_text_clipped(
            canvas,
            font,
            centered(&count, model.count),
            model.baseline,
            &count,
            text_size,
            text_color,
            clip_top,
            clip_bottom,
        );
        if let (Some(Some(offer)), Some(area)) = (accounts.get(line), model.account) {
            skins::on(canvas).rows(clip_top, clip_bottom).button(
                area,
                &looks::transcript::small_control(button_color),
                State::REST.disabled(in_pane),
            );
            let chevron_x = area.x + area.width - PREPARED_ACCOUNT_PADDING - chevron_width;
            let label = fit_text_prefix(
                font,
                &offer.label,
                chevron_x - area.x - PREPARED_ACCOUNT_PADDING * 2,
                text_size,
            );
            draw_text_clipped(
                canvas,
                font,
                area.x + PREPARED_ACCOUNT_PADDING,
                model.baseline,
                &label,
                text_size,
                text_color,
                clip_top,
                clip_bottom,
            );
            crate::draw_chevron(
                canvas,
                chevron_x,
                area.y + area.height / 2,
                true,
                text_color,
                clip_top,
                clip_bottom,
            );
        }
    }
    let text = fit_text_prefix(font, prepared_messages_hint(), layout.text_limit, text_size);
    let text_width_taken = text_width(font, &text, text_size).ceil() as i32;
    draw_text_clipped(
        canvas,
        font,
        layout.text_right - text_width_taken,
        layout.baseline,
        &text,
        text_size,
        theme.color(palette.message_time),
        clip_top,
        clip_bottom,
    );
    pill(
        canvas,
        layout.start,
        crate::ui::view::panels_localization::text("prepared.start"),
        true,
    );
    pill(
        canvas,
        layout.add,
        prepared_fleet_add_label(),
        fleet.may_add(),
    );
}
