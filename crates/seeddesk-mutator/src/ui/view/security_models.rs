//! How the window shows access to security models, Codex's Daybreak Blue and
//! Claude's Mythos: a small badge beside an account's name wherever accounts
//! are listed, and the plain words that say what it stands for.
//!
//! Every fact here comes from [`crate::SecurityAccountStatus`]. Blue access is
//! derived from each account's own model list: only fresh, confirmed access
//! draws its badge, and a check that failed or grew old after once confirming
//! it draws an unconfirmed one in the warning colour, because that account
//! cannot start or continue such a chat until it is confirmed again. Mythos
//! is what the person marked the account as having. An account without
//! access, or one never checked, draws nothing.

use super::*;
use crate::ui::skins::{self, looks};
use crate::{themed, SecurityAccess, SecurityAccountStatus, SecurityOffering};
use seeddesk_ui::appearance::skin::State;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SecurityBadge {
    offering: SecurityOffering,
    /// Whether a fresh reading of the account's models confirms access.
    /// Otherwise the account had it when last confirmed, but that reading
    /// failed or is too old to rely on now.
    confirmed: bool,
}

impl SecurityBadge {
    pub(crate) fn confirmed(offering: SecurityOffering) -> Self {
        Self {
            offering,
            confirmed: true,
        }
    }

    pub(crate) fn of(status: Option<&SecurityAccountStatus>) -> Option<Self> {
        let status = status?;
        match status.access {
            SecurityAccess::Available => Some(Self::confirmed(status.offering)),
            SecurityAccess::Stale if !status.models.is_empty() => Some(Self {
                offering: status.offering,
                confirmed: false,
            }),
            SecurityAccess::Stale | SecurityAccess::Unavailable | SecurityAccess::Unknown => None,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match (self.offering, self.confirmed) {
            (SecurityOffering::DaybreakBlue, true) => text("daybreak.badge"),
            (SecurityOffering::DaybreakBlue, false) => text("daybreak.badge_unconfirmed"),
            (SecurityOffering::Mythos, _) => text("mythos.badge"),
        }
    }

    pub(crate) fn spoken(self) -> &'static str {
        match (self.offering, self.confirmed) {
            (SecurityOffering::DaybreakBlue, true) => text("daybreak.spoken"),
            (SecurityOffering::DaybreakBlue, false) => text("daybreak.spoken_unconfirmed"),
            (SecurityOffering::Mythos, _) => text("mythos.spoken"),
        }
    }

    /// The colour of the badge's outline and word: the offering's own colour
    /// when confirmed, the warning colour while it is not.
    pub(crate) fn color(self) -> Color {
        if self.confirmed {
            security_color(self.offering)
        } else {
            usage_low_text_color()
        }
    }
}

pub(crate) fn security_color(offering: SecurityOffering) -> Color {
    match offering {
        SecurityOffering::DaybreakBlue => themed(|palette| palette.models.daybreak_blue),
        SecurityOffering::Mythos => themed(|palette| palette.models.mythos),
    }
}

pub(crate) fn security_chat_fact(offering: SecurityOffering) -> &'static str {
    match offering {
        SecurityOffering::DaybreakBlue => text("fact.daybreak"),
        SecurityOffering::Mythos => text("fact.mythos"),
    }
}

const SECURITY_BADGE_PADDING: f32 = 4.0;
pub(crate) const SECURITY_BADGE_GAP: i32 = 6;

/// How wide `badge` is drawn with its word at `size`, not counting the gap
/// before it.
pub(crate) fn security_badge_width(font: &Font, badge: SecurityBadge, size: f32) -> i32 {
    (text_width(font, badge.label(), size) + SECURITY_BADGE_PADDING * 2.0).ceil() as i32
}

/// Draw `badge` with its left edge at `left` and its word on `baseline`,
/// answering how far right it reaches.
pub(crate) fn render_security_badge(
    canvas: &mut Canvas<'_>,
    font: &Font,
    left: i32,
    baseline: i32,
    size: f32,
    badge: SecurityBadge,
) -> i32 {
    let width = security_badge_width(font, badge, size);
    let height = (size * 1.45).ceil() as i32;
    let top = baseline - (size * 1.08).round() as i32;
    let color = badge.color();
    skins::on(canvas).card(
        Area {
            x: left,
            y: top,
            width,
            height,
        },
        &looks::outlined_only(color, 1, height / 2),
        State::REST,
    );
    draw_text(
        canvas,
        font,
        left + SECURITY_BADGE_PADDING.round() as i32,
        baseline,
        badge.label(),
        size,
        color,
    );
    left + width
}

/// The Daybreak Blue models `status` names, by the short names the window
/// gives them everywhere else; a model the catalog does not know keeps the
/// provider's own name.
fn blue_model_names(status: &SecurityAccountStatus) -> String {
    status
        .models
        .iter()
        .map(|provider_id| {
            AgentModel::ALL
                .into_iter()
                .find(|model| {
                    model.security_offering() == Some(SecurityOffering::DaybreakBlue)
                        && model.repair_model().provider_id() == Some(provider_id.as_str())
                })
                .map_or_else(
                    || provider_id.clone(),
                    |model| model.short_label().to_owned(),
                )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// One plain line saying what `status` means for chats on security models,
/// for an account that has or had access; `None` for every other account,
/// which the usage card says nothing about.
pub(crate) fn security_usage_line(status: &SecurityAccountStatus, now: u64) -> Option<String> {
    SecurityBadge::of(Some(status)).and_then(|_| security_account_text(status, now))
}

/// What an account's Settings row says about security models: for Blue
/// whatever its access is, and for Mythos that the account is marked.
pub(crate) fn security_account_text(status: &SecurityAccountStatus, now: u64) -> Option<String> {
    if status.offering == SecurityOffering::Mythos {
        return (status.access == SecurityAccess::Available)
            .then(|| text("mythos.marked").to_owned());
    }
    Some(match status.access {
        SecurityAccess::Available => format_message(
            "daybreak.confirmed",
            &[("models", &blue_model_names(status))],
        ),
        SecurityAccess::Stale if !status.models.is_empty() => {
            daybreak_unconfirmed_text(status, now)
        }
        SecurityAccess::Unavailable => text("daybreak.none").to_owned(),
        SecurityAccess::Stale | SecurityAccess::Unknown => text("daybreak.unknown").to_owned(),
    })
}

fn daybreak_unconfirmed_text(status: &SecurityAccountStatus, now: u64) -> String {
    let age = status
        .checked_unix_ms
        .and_then(|checked| crate::usage_span_text(now.saturating_sub(checked)))
        .unwrap_or_else(|| text("daybreak.moments").to_owned());
    format_message(
        if status.error.is_some() {
            "daybreak.unconfirmed_failed"
        } else {
            "daybreak.unconfirmed_old"
        },
        &[("age", &age)],
    )
}
