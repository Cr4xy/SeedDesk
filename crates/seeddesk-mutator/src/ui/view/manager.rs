use super::*;
use crate::manager::ManagerIdentity;
use crate::ui::view::panels_localization::{format as panel_format, text as panel_text};
use crate::{themed_metric, themed_text};

const MANAGER_CONTENT_MARGIN: i32 = 30;
/// How far below the content's top the merge-manager view's list and reading
/// pane begin, under the two heading lines.
pub(crate) const MANAGER_BODY_TOP_GAP: i32 = 62;
const MANAGER_DECISION_GAP: i32 = 12;
pub(crate) const MANAGER_BODY_BOTTOM_GAP: i32 = 20;
pub(crate) fn manager_event_row_height() -> i32 {
    themed_metric(|spacing| spacing.manager.event_row_height)
}
pub(crate) const MANAGER_EVENT_ROW_GAP: i32 = 5;
/// The narrowest the newest line of an entry may be drawn beside its name.
/// Less room than this shows nothing of that line rather than an ellipsis.
const MANAGER_ROW_TAIL_MINIMUM: i32 = 60;
/// How far below the content's top the Back control sits, which centers it
/// against the view's two heading lines.
const MANAGER_BACK_TOP_GAP: i32 = 10;
pub(crate) fn manager_detail_text_size() -> f32 {
    themed_text(|typography| typography.manager.detail)
}
const MANAGER_DETAIL_PADDING: i32 = 14;
pub(crate) use seeddesk_mutator_paint::short_oid;

pub(crate) fn manager_content_column(sidebar: i32, width: i32) -> (i32, i32) {
    let left = sidebar + MANAGER_CONTENT_MARGIN;
    (left, width.saturating_sub(left + MANAGER_CONTENT_MARGIN))
}

pub(crate) fn manager_body_area(sidebar: i32, width: i32, height: i32, content_top: i32) -> Area {
    let (left, column_width) = manager_content_column(sidebar, width);
    let top = content_top.saturating_add(MANAGER_BODY_TOP_GAP);
    Area {
        x: left,
        y: top,
        width: column_width,
        height: height
            .saturating_sub(MANAGER_BODY_BOTTOM_GAP)
            .saturating_sub(top)
            .max(0),
    }
}

/// Row 0 is the newest visible event (manager_scroll events back), keeping row indices identical
/// between rendering and click hit-testing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ManagerListLayout {
    pub(crate) body: Area,
    pub(crate) capacity: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ManagerDecisionLayout {
    pub(crate) card: Area,
    pub(crate) changes: Area,
    pub(crate) accept: Area,
    pub(crate) solve: Area,
}

/// Each banner corresponds to a single manager phase, so at most one card appears above the list
/// and shifts the list down by its height.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ManagerBanner {
    RepairDecision,
    DependencyApproval {
        releases: usize,
        refusals: usize,
        declined: bool,
    },
    StopValidation,
}

fn manager_dependency_header_height() -> i32 {
    seeddesk_ui::appearance::metric(68)
}
fn manager_dependency_row_height() -> i32 {
    seeddesk_ui::appearance::metric(76)
}
fn manager_dependency_row_gap() -> i32 {
    seeddesk_ui::appearance::metric(8)
}
fn manager_dependency_refusal_height() -> i32 {
    seeddesk_ui::appearance::metric(22)
}
fn manager_dependency_more_height() -> i32 {
    seeddesk_ui::appearance::metric(24)
}
const MANAGER_DEPENDENCY_APPROVE_WIDTH: i32 = 124;
const MANAGER_DEPENDENCY_DECLINE_WIDTH: i32 = 132;
const MANAGER_DEPENDENCY_LIST_RESERVE: i32 = 70;

fn manager_dependency_rows_and_height(
    releases: usize,
    refusals: usize,
    body_height: i32,
) -> (usize, i32) {
    let refusal_height = if refusals > 0 {
        8i32.saturating_add(
            i32::try_from(refusals)
                .unwrap_or(i32::MAX)
                .saturating_mul(manager_dependency_refusal_height()),
        )
    } else {
        0
    };
    let max_card_height = body_height
        .saturating_sub(MANAGER_DEPENDENCY_LIST_RESERVE)
        .max(manager_dependency_header_height() + manager_dependency_row_height() + 16);
    let base_height = manager_dependency_header_height()
        .saturating_add(refusal_height)
        .saturating_add(14);
    let stride = manager_dependency_row_height() + manager_dependency_row_gap();
    let visible = if releases == 0 {
        0
    } else {
        let full_rows_height = i32::try_from(releases)
            .unwrap_or(i32::MAX)
            .saturating_mul(stride)
            .saturating_sub(manager_dependency_row_gap());
        if base_height.saturating_add(full_rows_height) <= max_card_height {
            releases
        } else {
            let room = max_card_height
                .saturating_sub(base_height)
                .saturating_sub(manager_dependency_more_height());
            let fit = room
                .saturating_add(manager_dependency_row_gap())
                .checked_div(stride)
                .unwrap_or(1)
                .max(1);
            usize::try_from(fit).unwrap_or(1).min(releases)
        }
    };
    let mut height = manager_dependency_header_height();
    if visible > 0 {
        let count = i32::try_from(visible).unwrap_or(i32::MAX);
        height = height.saturating_add(
            count
                .saturating_mul(stride)
                .saturating_sub(manager_dependency_row_gap()),
        );
    }
    if visible < releases {
        height = height.saturating_add(manager_dependency_more_height());
    }
    height = height.saturating_add(refusal_height).saturating_add(14);
    (visible, height)
}

impl ManagerBanner {
    fn height_in(self, body_height: i32) -> i32 {
        let theme = mutator_theme();
        match self {
            Self::RepairDecision => theme.metric(theme.spacing().manager.decision_height),
            Self::DependencyApproval {
                releases, refusals, ..
            } => manager_dependency_rows_and_height(releases, refusals, body_height).1,
            Self::StopValidation => theme.metric(theme.spacing().manager.stop_height),
        }
    }
}

pub(crate) fn manager_banner(manager: &MergeManagerModel) -> Option<ManagerBanner> {
    if manager.unexpected_repair_decision().is_some() {
        Some(ManagerBanner::RepairDecision)
    } else if let Some(question) = manager.dependency_approval() {
        Some(ManagerBanner::DependencyApproval {
            releases: question.releases.len(),
            refusals: question.refusals.len(),
            declined: question.decline_operation_id.is_some(),
        })
    } else if manager.stoppable_validation().is_some() {
        Some(ManagerBanner::StopValidation)
    } else {
        None
    }
}

/// The list as it stood when the pointer took it: which entry each row is, and
/// the card above them. What an entry says still follows the manager; new
/// entries and another card wait until the pointer leaves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HeldManagerRows {
    keys: Vec<u64>,
    banner: Option<ManagerBanner>,
}

impl HeldManagerRows {
    pub(crate) fn of(manager: &MergeManagerModel) -> Self {
        Self {
            keys: manager.entries().iter().map(|entry| entry.key).collect(),
            banner: manager_banner(manager),
        }
    }
}

/// The entry of every row, newest first. A held row whose entry the history
/// has dropped meanwhile keeps its place and holds nothing.
pub(crate) fn manager_rows<'a>(
    manager: &'a MergeManagerModel,
    held: Option<&HeldManagerRows>,
) -> Vec<Option<&'a ManagerEntry>> {
    let entries = manager.entries();
    let Some(held) = held else {
        return entries.into_iter().map(Some).collect();
    };
    let by_key: std::collections::HashMap<u64, &ManagerEntry> = entries
        .into_iter()
        .map(|entry| (entry.key, entry))
        .collect();
    held.keys
        .iter()
        .map(|key| by_key.get(key).copied())
        .collect()
}

pub(crate) fn manager_row_count(
    manager: &MergeManagerModel,
    held: Option<&HeldManagerRows>,
) -> usize {
    held.map_or(manager.entries.len(), |held| held.keys.len())
}

/// The card the list leaves room for.
pub(crate) fn shown_manager_banner(
    manager: &MergeManagerModel,
    held: Option<&HeldManagerRows>,
) -> Option<ManagerBanner> {
    held.map_or_else(|| manager_banner(manager), |held| held.banner)
}

/// Whether the manager still asks what the card above the list shows. While
/// it does not, the card's room stays empty and answers nothing.
pub(crate) fn manager_card_stands(
    manager: &MergeManagerModel,
    held: Option<&HeldManagerRows>,
) -> bool {
    held.is_none_or(|held| held.banner == manager_banner(manager))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ManagerDependencyRowLayout {
    pub(crate) row: Area,
    pub(crate) approve: Option<Area>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ManagerDependencyLayout {
    pub(crate) card: Area,
    /// The shown releases, from the question's `first` on.
    pub(crate) rows: Vec<ManagerDependencyRowLayout>,
    pub(crate) first: usize,
    pub(crate) hidden_releases: usize,
    pub(crate) more_top: Option<i32>,
    pub(crate) refusals_top: i32,
    pub(crate) decline: Option<Area>,
}

impl ManagerDependencyLayout {
    /// Where the release at `index` of the question is drawn, while it is.
    pub(crate) fn row(&self, index: usize) -> Option<&ManagerDependencyRowLayout> {
        self.rows.get(index.checked_sub(self.first)?)
    }

    /// The bar the releases scroll by, in the margin the card always keeps
    /// beside them; it draws nothing while every release is shown.
    pub(crate) fn scrollbar(&self) -> Scrollbar {
        let (top, bottom) = self
            .rows
            .first()
            .zip(self.rows.last())
            .map_or((self.card.y, self.card.y), |(first, last)| {
                (first.row.y, last.row.y + last.row.height)
            });
        Scrollbar {
            x: self.card.x + self.card.width - (15 + scrollbar_width()) / 2,
            track_top: top,
            track_height: bottom - top,
            total: i64::try_from(self.rows.len() + self.hidden_releases).unwrap_or(i64::MAX),
            visible: i64::try_from(self.rows.len()).unwrap_or(i64::MAX),
            offset: i64::try_from(self.first).unwrap_or(i64::MAX),
        }
    }

    /// How far the releases scroll.
    pub(crate) fn furthest(&self) -> usize {
        self.hidden_releases
    }
}

#[cfg(test)]
pub(crate) fn manager_dependency_layout(
    sidebar: i32,
    width: i32,
    height: i32,
    content_top: i32,
    question: &seeddesk_workflow::merge_manager_protocol::DependencyApprovalQuestion,
) -> ManagerDependencyLayout {
    manager_dependency_layout_from(sidebar, width, height, content_top, question, 0)
}

/// The card with its releases scrolled to the one at `first`, or as near to
/// it as they go. Whole releases scroll, so that one is never offered for
/// approval with part of what it says out of sight.
pub(crate) fn manager_dependency_layout_from(
    sidebar: i32,
    width: i32,
    height: i32,
    content_top: i32,
    question: &seeddesk_workflow::merge_manager_protocol::DependencyApprovalQuestion,
    first: usize,
) -> ManagerDependencyLayout {
    let body = manager_body_area(sidebar, width, height, content_top);
    let declined = question.decline_operation_id.is_some();
    let (visible_count, card_height) = manager_dependency_rows_and_height(
        question.releases.len(),
        question.refusals.len(),
        body.height,
    );
    let card = Area {
        x: body.x,
        y: body.y,
        width: body.width,
        height: card_height,
    };
    let theme = mutator_theme();
    let inner_x = card.x + 15;
    let inner_width = card.width.saturating_sub(30).max(0);
    let button_height = theme.metric(theme.spacing().manager.decision_button_height);
    let decline_width = MANAGER_DEPENDENCY_DECLINE_WIDTH
        .min(inner_width / 3)
        .max(88);
    // Keep Decline in the card header so it stays visible even when many
    // releases await approval on the first landing.
    let decline = (!declined).then(|| Area {
        x: card.x + card.width - 15 - decline_width,
        y: card.y + 14,
        width: decline_width,
        height: button_height,
    });
    let approve_width = MANAGER_DEPENDENCY_APPROVE_WIDTH
        .min(inner_width / 3)
        .max(80);
    let mut y = card.y + manager_dependency_header_height();
    let mut rows = Vec::with_capacity(visible_count);
    let hidden_releases = question.releases.len().saturating_sub(visible_count);
    let first = first.min(hidden_releases);
    for release in question.releases.iter().skip(first).take(visible_count) {
        let row = Area {
            x: inner_x,
            y,
            width: inner_width,
            height: manager_dependency_row_height(),
        };
        let approve = release.listed.then(|| Area {
            x: row.x + row.width - approve_width - 10,
            y: row.y + (row.height - button_height) / 2,
            width: approve_width,
            height: button_height,
        });
        rows.push(ManagerDependencyRowLayout { row, approve });
        y = y.saturating_add(manager_dependency_row_height() + manager_dependency_row_gap());
    }
    if visible_count > 0 {
        y = y.saturating_sub(manager_dependency_row_gap());
    }
    let more_top = if hidden_releases > 0 {
        let top = y.saturating_add(theme.metric(16));
        y = y.saturating_add(manager_dependency_more_height());
        Some(top)
    } else {
        None
    };
    let refusals_top = y.saturating_add(8);
    ManagerDependencyLayout {
        card,
        rows,
        first,
        hidden_releases,
        more_top,
        refusals_top,
        decline,
    }
}

pub(crate) fn manager_dependency_approve_label(
    release: &seeddesk_workflow::merge_manager_protocol::DependencyApprovalRelease,
) -> String {
    panel_format(
        "manager.dependency.approve_accessible",
        &[("name", &release.name), ("version", &release.version)],
    )
}

const MANAGER_DEPENDENCY_LIST_SAYS_CHARS: usize = 512;

/// Listed release reasons are untrusted candidate data: keep separate from SeedDesk text and escape
/// control, bidi, and invisible characters.
pub(crate) fn manager_dependency_row_text(
    release: &seeddesk_workflow::merge_manager_protocol::DependencyApprovalRelease,
) -> (String, Option<String>) {
    use seeddesk_workflow::merge_manager_protocol::DependencyApprovalKind;
    let eligible = release
        .eligible_date
        .as_ref()
        .map(|date| panel_format("manager.dependency.row.eligible", &[("date", date)]));
    if release.kind == DependencyApprovalKind::YoungRelease && release.listed {
        let date =
            eligible.unwrap_or_else(|| panel_text("manager.dependency.row.undated").to_owned());
        let seeddesk = format!(
            "{} · {date}",
            panel_text("manager.dependency.row.not_approved")
        );
        let list_says = (!release.reason.trim().is_empty()).then(|| {
            let text = crate::quarantine::sanitize_finding_text(
                &release.reason,
                MANAGER_DEPENDENCY_LIST_SAYS_CHARS,
            );
            panel_format("manager.dependency.row.list_says", &[("text", &text)])
        });
        return (seeddesk, list_says);
    }
    let mut parts = Vec::new();
    if release.listed {
        parts.push(panel_text("manager.dependency.row.not_approved").to_owned());
    }
    parts.extend(eligible);
    if !release.reason.trim().is_empty() {
        parts.push(release.reason.clone());
    }
    (parts.join(" · "), None)
}

pub(crate) fn manager_dependency_decline_label() -> &'static str {
    panel_text("manager.dependency.decline_accessible")
}

pub(crate) fn manager_dependency_draft_text(
    question: &seeddesk_workflow::merge_manager_protocol::DependencyApprovalQuestion,
) -> String {
    let mut lines = Vec::new();
    for release in &question.releases {
        let kind = match release.kind {
            seeddesk_workflow::merge_manager_protocol::DependencyApprovalKind::YoungRelease => {
                panel_text("manager.dependency.kind.young")
            }
            seeddesk_workflow::merge_manager_protocol::DependencyApprovalKind::UnestablishedCrate => {
                panel_text("manager.dependency.kind.unestablished")
            }
        };
        let mut entry = format!(
            "- {} {} ({}) — {} (SHA-256: {})",
            release.name, release.version, release.ecosystem, kind, release.sha256
        );
        if let Some(date) = &release.eligible_date {
            entry.push_str(&format!(
                " · {}",
                panel_format("manager.dependency.row.eligible", &[("date", date)])
            ));
        }
        lines.push(entry);
    }
    for refusal in &question.refusals {
        lines.push(format!("- {refusal}"));
    }
    panel_format(
        "manager.dependency.draft_intro",
        &[
            ("oid", short_oid(&question.commit_oid)),
            ("releases", &lines.join("\n")),
        ],
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ManagerStopLayout {
    pub(crate) card: Area,
    pub(crate) stop: Area,
}

/// The stop control sits at the left of its card, where the first control of
/// the decision card above it also stands.
pub(crate) fn manager_stop_layout(sidebar: i32, width: i32, content_top: i32) -> ManagerStopLayout {
    let theme = mutator_theme();
    let spacing = &theme.spacing().manager;
    let button_height = theme.metric(spacing.decision_button_height);
    let (left, content_width) = manager_content_column(sidebar, width);
    let card = Area {
        x: left,
        y: content_top + MANAGER_BODY_TOP_GAP,
        width: content_width,
        height: theme.metric(spacing.stop_height),
    };
    ManagerStopLayout {
        card,
        stop: Area {
            x: card.x + 15,
            y: card.y + card.height - button_height - 12,
            width: card.width.saturating_sub(30) / 2,
            height: button_height,
        },
    }
}

/// Buttons are ordered as read-then-decide because nothing else on the card shows what the stopped
/// repair did, so viewing the patch must precede accepting it.
pub(crate) fn manager_decision_layout(
    sidebar: i32,
    width: i32,
    content_top: i32,
) -> ManagerDecisionLayout {
    let theme = mutator_theme();
    let spacing = &theme.spacing().manager;
    let button_height = theme.metric(spacing.decision_button_height);
    let (left, content_width) = manager_content_column(sidebar, width);
    let card = Area {
        x: left,
        y: content_top + MANAGER_BODY_TOP_GAP,
        width: content_width,
        height: theme.metric(spacing.decision_height),
    };
    let button_gap = 10;
    let button_width = card.width.saturating_sub(30 + button_gap * 2) / 3;
    let button_y = card.y + card.height - button_height - 12;
    let button = |column: i32| Area {
        x: card.x + 15 + (button_width + button_gap) * column,
        y: button_y,
        width: button_width,
        height: button_height,
    };
    ManagerDecisionLayout {
        card,
        changes: button(0),
        accept: button(1),
        solve: button(2),
    }
}

impl ManagerListLayout {
    pub(crate) fn row_top(self, row: usize) -> i32 {
        self.body.y.saturating_add(
            i32::try_from(row)
                .unwrap_or(i32::MAX)
                .saturating_mul(manager_event_row_height() + MANAGER_EVENT_ROW_GAP),
        )
    }

    pub(crate) fn row_at(self, position: (f64, f64)) -> Option<usize> {
        let (x, y) = position;
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        if x < f64::from(self.body.x) || x >= f64::from(self.body.x.saturating_add(self.body.width))
        {
            return None;
        }
        let offset = (y.floor() as i32).checked_sub(self.body.y)?;
        if offset < 0 {
            return None;
        }
        let stride = manager_event_row_height() + MANAGER_EVENT_ROW_GAP;
        if offset % stride >= manager_event_row_height() {
            return None;
        }
        let row = usize::try_from(offset / stride).ok()?;
        (row < self.capacity).then_some(row)
    }
}

pub(crate) fn manager_list_layout(
    sidebar: i32,
    width: i32,
    height: i32,
    content_top: i32,
    banner: Option<ManagerBanner>,
) -> ManagerListLayout {
    let mut body = manager_body_area(sidebar, width, height, content_top);
    if let Some(banner) = banner {
        let shift = banner.height_in(body.height) + MANAGER_DECISION_GAP;
        body.y = body.y.saturating_add(shift);
        body.height = body.height.saturating_sub(shift);
    }
    let capacity = usize::try_from(
        body.height
            .saturating_add(MANAGER_EVENT_ROW_GAP)
            .checked_div(manager_event_row_height() + MANAGER_EVENT_ROW_GAP)
            .unwrap_or(0)
            .max(0),
    )
    .unwrap_or(0);
    ManagerListLayout { body, capacity }
}

/// Caches per-line wrapped-row counts for the current width and font, retaining source byte ranges
/// only for visible rows while keeping the scroll top in source coordinates across resizes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ManagerDetailLayout {
    pub(crate) body: Area,
    /// The width one line is wrapped into, inside the pane's padding and
    /// clear of its scrollbar.
    pub(crate) text_width: i32,
    pub(crate) rows: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ManagerDetailRow {
    pub(crate) line: usize,
    pub(crate) range: Range<usize>,
}

pub(crate) trait ManagerRowSource {
    fn lines(&self) -> &[String];
    fn row_counts(&self, layout: ManagerDetailLayout, font: &Font) -> Vec<usize> {
        self.lines()
            .iter()
            .map(|line| layout.wrapped(font, line).len())
            .collect()
    }
}
impl ManagerRowSource for Vec<String> {
    fn lines(&self) -> &[String] {
        self
    }
}
impl<const N: usize> ManagerRowSource for [String; N] {
    fn lines(&self) -> &[String] {
        self
    }
}
impl ManagerRowSource for [String] {
    fn lines(&self) -> &[String] {
        self
    }
}
impl ManagerRowSource for ManagerEntryDetail {
    fn lines(&self) -> &[String] {
        &self.lines
    }
    fn row_counts(&self, layout: ManagerDetailLayout, font: &Font) -> Vec<usize> {
        let face_key =
            seeddesk_ui::appearance::face_key(seeddesk_ui::appearance::theme::FaceRole::Interface);
        let key = (
            self.content_revision,
            layout.text_width,
            manager_detail_text_size().to_bits(),
            font as *const Font as usize,
            face_key.face as u8,
            face_key.bundle.map(|id| id.0),
        );
        let mut cached = self.wrapped_rows.borrow_mut();
        if cached.key != Some(key) {
            cached.counts = self
                .lines
                .iter()
                .map(|line| layout.wrapped(font, line).len())
                .collect();
            cached.key = Some(key);
        }
        cached.counts.clone()
    }
}

impl ManagerDetailLayout {
    /// Returns source byte ranges rather than copied strings so pointer hits map to source
    /// positions and clipboard copies preserve exact indentation; always returns at least one row
    /// (including for empty lines).
    fn wrapped(self, font: &Font, line: &str) -> Vec<Range<usize>> {
        wrap_offsets(
            line,
            self.text_width.max(1) as f32,
            character_advance(font, manager_detail_text_size()),
        )
    }

    pub(crate) fn rendered(
        self,
        font: &Font,
        source: &(impl ManagerRowSource + ?Sized),
        first: usize,
    ) -> Vec<ManagerDetailRow> {
        let counts = source.row_counts(self, font);
        let first = first.min(counts.iter().sum::<usize>().saturating_sub(self.rows));
        let mut skip = first;
        let mut drawn = Vec::new();
        for (line, count) in counts.into_iter().enumerate() {
            if skip >= count {
                skip -= count;
                continue;
            }
            for range in self
                .wrapped(font, &source.lines()[line])
                .into_iter()
                .skip(skip)
            {
                if drawn.len() == self.rows {
                    return drawn;
                }
                drawn.push(ManagerDetailRow { line, range });
            }
            skip = 0;
        }
        drawn
    }

    pub(crate) fn last_start(
        self,
        font: &Font,
        source: &(impl ManagerRowSource + ?Sized),
    ) -> usize {
        source
            .row_counts(self, font)
            .iter()
            .sum::<usize>()
            .saturating_sub(self.rows)
    }

    pub(crate) fn clamped(
        self,
        font: &Font,
        source: &(impl ManagerRowSource + ?Sized),
        scroll: impl Into<ManagerDetailScroll>,
    ) -> usize {
        let counts = source.row_counts(self, font);
        let last = counts.iter().sum::<usize>().saturating_sub(self.rows);
        match scroll.into() {
            ManagerDetailScroll::Tail => last,
            ManagerDetailScroll::At(position) => {
                let Some(line) = source.lines().get(position.line) else {
                    return 0;
                };
                let ranges = self.wrapped(font, line);
                let row = ranges
                    .iter()
                    .rposition(|range| range.start <= position.byte)
                    .unwrap_or(0);
                counts
                    .iter()
                    .take(position.line)
                    .sum::<usize>()
                    .saturating_add(row)
                    .min(last)
            }
        }
    }

    pub(crate) fn source_position(
        self,
        font: &Font,
        source: &(impl ManagerRowSource + ?Sized),
        row: usize,
    ) -> TextPosition {
        let counts = source.row_counts(self, font);
        let mut row = row.min(counts.iter().sum::<usize>().saturating_sub(self.rows));
        for (line, count) in counts.into_iter().enumerate() {
            if row < count {
                let ranges = self.wrapped(font, &source.lines()[line]);
                return TextPosition {
                    line,
                    byte: ranges[row].start,
                };
            }
            row -= count;
        }
        TextPosition { line: 0, byte: 0 }
    }

    pub(crate) fn text_left(self) -> i32 {
        self.body.x + MANAGER_DETAIL_PADDING
    }

    pub(crate) fn row_top(self, row: usize) -> i32 {
        let theme = mutator_theme();
        let line_height = theme.metric(theme.spacing().manager.detail_line_height);
        self.body.y + MANAGER_DETAIL_PADDING + i32::try_from(row).unwrap_or(i32::MAX) * line_height
    }

    /// Maps a window coordinate to source-line coordinates so drag selection survives scrolling or
    /// re-wrapping; pointers above or below the drawn rows clamp to the first row's start or last
    /// row's end.
    pub(crate) fn position_at(
        self,
        font: &Font,
        source: &(impl ManagerRowSource + ?Sized),
        first: usize,
        x: f64,
        y: f64,
    ) -> Option<TextPosition> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let theme = mutator_theme();
        let line_height = theme.metric(theme.spacing().manager.detail_line_height);
        let detail_size = theme.text(theme.typography().manager.detail);
        let drawn = self.rendered(font, source, first);
        let last = drawn.len().checked_sub(1)?;
        let row = if y < f64::from(self.row_top(0)) {
            0
        } else {
            let rows_down = (y - f64::from(self.row_top(0))) / f64::from(line_height);
            if rows_down >= last as f64 {
                last
            } else {
                rows_down as usize
            }
        };
        let row = drawn.get(row)?;
        let line = source.lines().get(row.line)?;
        let text = line.get(row.range.clone())?;
        if y >= f64::from(self.row_top(last).saturating_add(line_height)) {
            return Some(TextPosition {
                line: row.line,
                byte: row.range.end,
            });
        }
        let byte = byte_offset_at_x(
            text,
            (x - f64::from(self.text_left())) as f32,
            character_advance(font, detail_size),
        );
        Some(TextPosition {
            line: row.line,
            byte: row.range.start.saturating_add(byte),
        })
    }

    /// The pane's scrollbar, inside the padding its text is inset by and
    /// counting the same visual rows used by drawing and pointer selection.
    pub(crate) fn scrollbar(
        self,
        font: &Font,
        source: &(impl ManagerRowSource + ?Sized),
        scroll: impl Into<ManagerDetailScroll>,
    ) -> Scrollbar {
        let total = source.row_counts(self, font).iter().sum::<usize>();
        let offset = self.clamped(font, source, scroll);
        Scrollbar {
            x: self.body.x + self.body.width - MANAGER_DETAIL_PADDING - scrollbar_width(),
            track_top: self.body.y + MANAGER_DETAIL_PADDING,
            track_height: self
                .body
                .height
                .saturating_sub(MANAGER_DETAIL_PADDING * 2)
                .max(0),
            total: i64::try_from(total).unwrap_or(i64::MAX),
            // The final screenful is what one screen of this text holds, so a
            // thumb dragged to the track's end lands exactly on the last line
            // the pane may start at.
            visible: i64::try_from(self.rows.min(total)).unwrap_or(i64::MAX),
            offset: i64::try_from(offset).unwrap_or(i64::MAX),
        }
    }
}

pub(crate) fn manager_detail_layout(
    sidebar: i32,
    width: i32,
    height: i32,
    content_top: i32,
) -> ManagerDetailLayout {
    let theme = mutator_theme();
    let line_height = theme.metric(theme.spacing().manager.detail_line_height);
    let body = manager_body_area(sidebar, width, height, content_top);
    let text_width = body
        .width
        .saturating_sub(MANAGER_DETAIL_PADDING * 2)
        .saturating_sub(scrollbar_width() + 8)
        .max(1);
    let rows = usize::try_from(
        body.height
            .saturating_sub(MANAGER_DETAIL_PADDING * 2 + line_height)
            .checked_div(line_height)
            .unwrap_or(0)
            .max(0),
    )
    .unwrap_or(0);
    ManagerDetailLayout {
        body,
        text_width,
        rows,
    }
}

pub(crate) fn manager_entry_text(entry: &ManagerEntry) -> Result<Vec<String>> {
    crate::manager::canonical_manager_text(|| manager_entry_text_canonical(entry))
}
fn manager_entry_text_canonical(entry: &ManagerEntry) -> Result<Vec<String>> {
    let mut lines = ManagerDetailBuilder::new()?;
    for segment in &entry.body {
        match segment {
            ManagerSegment::Note(note) => {
                let indent = " ".repeat(note.timestamp.chars().count());
                for (offset, line) in note.text.lines().enumerate() {
                    let line = if offset == 0 {
                        format!("{}  {line}", note.timestamp)
                    } else {
                        // A captured failure runs to many lines; hanging them
                        // under the first keeps the stamp reading as one.
                        format!("{indent}  {line}")
                    };
                    lines.push(&line)?;
                }
            }
            ManagerSegment::Child(child) => {
                if !lines.lines.is_empty() {
                    lines.push("")?;
                }
                lines.push(&panel_format(
                    "p0155",
                    &[
                        ("value0", &child.label),
                        ("value1", &format!("{}", child.output_path.display())),
                    ],
                ))?;
                match read_manager_log(&child.output_path) {
                    Ok(child_lines) if !child_lines.is_empty() => {
                        for line in child_lines {
                            lines.push(&line)?;
                        }
                    }
                    outcome => {
                        match outcome {
                            Ok(_) => lines.push(&panel_format(
                                "p0156",
                                &[("value0", &format!("{}", child.output_path.display()))],
                            ))?,
                            Err(error) => lines.push(&panel_format(
                                "p0157",
                                &[("error", &format!("{:#}", error))],
                            ))?,
                        }
                        for (_, line) in &child.lines {
                            lines.push(line)?;
                        }
                    }
                }
            }
        }
    }
    if lines.lines.is_empty() {
        lines.push(panel_text("p0158"))?;
    }
    lines.finish()
}

pub(crate) fn manager_back_area(sidebar: i32, width: i32, content_top: i32) -> Area {
    let theme = mutator_theme();
    let spacing = &theme.spacing().manager;
    let back_width = theme.metric(spacing.back_width);
    let (left, column_width) = manager_content_column(sidebar, width);
    Area {
        x: left
            .saturating_add(column_width)
            .saturating_sub(back_width)
            .max(left),
        y: content_top.saturating_add(MANAGER_BACK_TOP_GAP),
        width: back_width.min(column_width),
        height: theme.metric(spacing.back_height),
    }
}

/// The dim line above an entry's name: when it began, how it is going, and how
/// much it has said. The line count is what this window took in; a gate's raw
/// log can be longer.
pub(crate) fn manager_entry_identity(entry: &ManagerEntry) -> String {
    manager_identity_label(&ManagerIdentity::of(entry))
}
pub(crate) fn manager_identity_label(facts: &ManagerIdentity) -> String {
    let timestamp = if !facts.timestamp.is_empty() {
        facts.timestamp.clone()
    } else {
        panel_text("manager.identity.unnamed").to_owned()
    };
    let status_key = manager_status_key(facts.outcome, facts.running);
    let mut identity = status_key.map_or_else(
        || timestamp.clone(),
        |key| {
            panel_format(
                "manager.identity.status",
                &[("timestamp", &timestamp), ("status", panel_text(key))],
            )
        },
    );
    if let ManagerEntryKind::Milestone { event_id } = facts.kind {
        identity = panel_format(
            "manager.identity.event",
            &[("identity", &identity), ("event_id", &event_id.to_string())],
        );
    }
    if facts.lines > 1 {
        let count = seeddesk_locale::presentation::preferences()
            .number_text(&facts.lines.to_string(), false);
        identity = panel_format(
            "manager.identity.lines",
            &[("identity", &identity), ("count", &count)],
        );
    }
    identity
}

fn manager_status_key(outcome: ManagerOutcome, running: bool) -> Option<&'static str> {
    match (outcome, running) {
        (ManagerOutcome::Failed, _) => Some("p0604"),
        (ManagerOutcome::Succeeded, _) => Some("manager.status.passed"),
        (ManagerOutcome::Unreported, true) => Some("manager.status.running"),
        (ManagerOutcome::Unreported, false) => None,
    }
}

/// Semantic UI name used by Point at..., window control, and footage scripts (title plus status);
/// omits local timestamps so rows keep stable identifiers.
pub(crate) fn manager_entry_name(
    entry: &ManagerEntry,
    names: &crate::manager::ProposalNames<'_>,
) -> String {
    let title = entry.display_title(names);
    match manager_status_key(entry.outcome, entry.running) {
        Some(status) => panel_format(
            "manager.row.name",
            &[("title", &title), ("status", panel_text(status))],
        ),
        None => title,
    }
}

fn manager_entry_color(theme: &MutatorTheme, entry: &ManagerEntry) -> Color {
    let palette = &theme.palette().manager;
    theme.color(match (entry.outcome, entry.running) {
        (ManagerOutcome::Failed, _) => palette.failed,
        (ManagerOutcome::Succeeded, _) => palette.succeeded,
        (ManagerOutcome::Unreported, true) => palette.running,
        (ManagerOutcome::Unreported, false) => palette.no_outcome,
    })
}

fn draw_manager_button(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &MutatorTheme,
    area: Area,
    look: &Look,
    label: &str,
    horizontal_inset: i32,
) {
    skins::on(canvas).button(area, look, State::REST);
    let size = theme.text(theme.typography().manager.button_label);
    let fitted = fit_text_prefix(font, label, area.width - horizontal_inset, size);
    let label_width = text_width(font, &fitted, size).ceil() as i32;
    draw_text(
        canvas,
        font,
        area.x + (area.width - label_width) / 2,
        area.y + theme.metric(22),
        &fitted,
        size,
        theme.color(theme.palette().manager.button_label),
    );
}

pub(crate) fn render_merge_manager(
    canvas: &mut Canvas<'_>,
    width: i32,
    height: i32,
    font: &Font,
    view: &MutatorView,
    content_top: i32,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().manager;
    let typography = &theme.typography().manager;
    let (content_left, content_width) = manager_content_column(view.sidebar_width, width);
    let reading = view.manager_detail.is_some();
    let chat_title = |identity: &str| view.chat_title(identity);
    let names = view.merge_manager.proposal_names(&chat_title);
    let heading = view
        .manager_detail
        .map(|detail| detail.display_title(&names));
    draw_text(
        canvas,
        font,
        content_left,
        content_top + 20,
        heading.as_deref().unwrap_or_else(|| panel_text("p0163")),
        theme.text(typography.title),
        theme.color(palette.title),
    );
    let hint = match (view.manager_detail, view.manager_scroll) {
        (Some(detail), _) => detail
            .identity_facts
            .as_ref()
            .map(manager_identity_label)
            .unwrap_or_else(|| detail.identity.clone()),
        (None, 0) => {
            let remaining = view
                .merge_manager
                .remaining_merges()
                .map(remaining_merges_label)
                .unwrap_or_else(|| panel_text("p0164").to_owned());
            panel_format("p0165", &[("remaining", &remaining)])
        }
        (None, scroll) => {
            crate::ui::view::panels_localization::count("manager.history", scroll as u64)
        }
    };
    let detail_controls_width = view
        .manager_detail
        .map_or(0, |_| theme.metric(theme.spacing().manager.back_width) + 20);
    // The Back control stands at the right of these headings while an
    // entry is open, so the line that names the entry stops short of it.
    draw_fitted_text(
        canvas,
        font,
        content_left,
        content_top + 43,
        &hint,
        content_width.saturating_sub(if reading { detail_controls_width } else { 0 }),
        theme.text(typography.hint),
        theme.color(palette.hint),
    );
    match view.manager_detail {
        Some(detail) => render_manager_entry_detail(
            canvas,
            view.sidebar_width,
            width,
            height,
            font,
            detail,
            content_top,
        ),
        None => render_manager_entry_list(canvas, width, height, font, view, content_top),
    }
}

/// The list of things the manager has done, one row each. A row names the
/// thing and shows the newest line of it; what a child printed while it
/// happened is behind that row, never a row of its own.
fn render_manager_entry_list(
    canvas: &mut Canvas<'_>,
    width: i32,
    height: i32,
    font: &Font,
    view: &MutatorView,
    content_top: i32,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().manager;
    let typography = &theme.typography().manager;
    let row_height = theme.metric(theme.spacing().manager.event_row_height);
    let identity_size = theme.text(typography.event_identity);
    let title_size = theme.text(typography.event_title);
    let tail_size = theme.text(typography.event_tail);
    let manager = view.merge_manager;
    let layout = manager_list_layout(
        view.sidebar_width,
        width,
        height,
        content_top,
        shown_manager_banner(manager, view.held_manager_rows),
    );
    if !manager_card_stands(manager, view.held_manager_rows) {
        // Its room stays, so the rows below it do.
    } else if let Some(phase) = manager.unexpected_repair_decision() {
        render_manager_repair_decision(
            canvas,
            view.sidebar_width,
            width,
            font,
            phase,
            content_top,
            view.manager_operations_pending[1],
        );
    } else if let Some(question) = manager.dependency_approval() {
        render_manager_dependency_approval(
            canvas,
            view.sidebar_width,
            width,
            height,
            font,
            question,
            content_top,
            &view.dependency_approvals_pending,
            view.dependency_decline_pending,
            view.dependency_first,
        );
    } else if let Some(stoppable) = manager.stoppable_validation() {
        render_manager_stop_offer(
            canvas,
            view.sidebar_width,
            width,
            font,
            &stoppable,
            content_top,
            view.manager_operations_pending[2],
        );
    }
    let chat_title = |identity: &str| view.chat_title(identity);
    let names = manager.proposal_names(&chat_title);
    let entries = manager_rows(manager, view.held_manager_rows);
    for (row, entry) in entries
        .iter()
        .skip(view.manager_scroll)
        .take(layout.capacity)
        .enumerate()
    {
        let y = layout.row_top(row);
        skins::on(canvas).card(
            Area {
                x: layout.body.x,
                y,
                width: layout.body.width,
                height: row_height,
            },
            &looks::manager::event_row(),
            State::REST.hovered(entry.is_some() && view.hovered_manager_event == Some(row)),
        );
        let Some(entry) = entry else {
            continue;
        };
        let row_width = layout.body.width - 28;
        draw_fitted_text(
            canvas,
            font,
            layout.body.x + 14,
            y + 15,
            &manager_entry_identity(entry),
            row_width,
            identity_size,
            manager_entry_color(&theme, entry),
        );
        let title = fit_text_prefix(font, &entry.display_title(&names), row_width, title_size);
        draw_text(
            canvas,
            font,
            layout.body.x + 14,
            y + 31,
            &title,
            title_size,
            theme.color(palette.event_title),
        );
        let Some(latest) = entry.row_tail(&names) else {
            continue;
        };
        let used = text_width(font, &title, title_size).ceil() as i32 + 14;
        let room = row_width.saturating_sub(used);
        if room < MANAGER_ROW_TAIL_MINIMUM {
            continue;
        }
        draw_fitted_text(
            canvas,
            font,
            layout.body.x + 14 + used,
            y + 31,
            &latest,
            room,
            tail_size,
            theme.color(palette.event_tail),
        );
    }
    if entries.is_empty() {
        draw_text(
            canvas,
            font,
            layout.body.x,
            layout.body.y + 28,
            if manager.online {
                panel_text("p0169")
            } else {
                panel_text("p0170")
            },
            theme.text(typography.empty),
            theme.color(palette.empty),
        );
    }
}

pub(crate) fn manager_stop_label(queued: usize) -> &'static str {
    if queued == 0 {
        panel_text("p0171")
    } else {
        panel_text("p0172")
    }
}

/// What stopping costs, said beside what it buys. A reader deciding this has
/// to know that a new attempt keeps passed checks with unchanged inputs.
pub(crate) fn manager_stop_detail(queued: usize) -> &'static str {
    if queued == 0 {
        panel_text("p0173")
    } else {
        panel_text("p0174")
    }
}

pub(crate) fn manager_stop_title(queued: usize) -> String {
    match queued {
        0 => panel_text("p0175").to_owned(),
        1 => panel_text("p0176").to_owned(),
        _ => panel_format("p0177", &[("queued", &format!("{}", queued))]),
    }
}

/// Renders the stop-run card, stating both consequence and cost: any queued merges go next, and a
/// new attempt reuses retained proofs for passed checks with unchanged inputs.
fn render_manager_stop_offer(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    width: i32,
    font: &Font,
    stoppable: &StoppableValidation,
    content_top: i32,
    pending: bool,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().manager;
    let typography = &theme.typography().manager;
    let layout = manager_stop_layout(sidebar, width, content_top);
    skins::on(canvas).card(layout.card, &looks::manager::stop_card(), State::REST);
    draw_fitted_text(
        canvas,
        font,
        layout.card.x + 15,
        layout.card.y + 26,
        &manager_stop_title(stoppable.queued),
        layout.card.width - 30,
        theme.text(typography.card_title),
        theme.color(palette.stop_card_title),
    );
    draw_fitted_text(
        canvas,
        font,
        layout.card.x + 15,
        layout.card.y + 48,
        manager_stop_detail(stoppable.queued),
        layout.card.width - 30,
        theme.text(typography.card_detail),
        theme.color(palette.stop_card_detail),
    );
    draw_manager_button(
        canvas,
        font,
        &theme,
        layout.stop,
        &looks::manager::stop(),
        if pending {
            panel_text("p0178")
        } else {
            manager_stop_label(stoppable.queued)
        },
        20,
    );
}

pub(crate) fn render_manager_repair_decision(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    width: i32,
    font: &Font,
    phase: &ManagerPhase,
    content_top: i32,
    pending: bool,
) {
    let ManagerPhase::AwaitingUnexpectedRepairDecision {
        broker_paths,
        acceptance_paths,
        ..
    } = phase
    else {
        return;
    };
    let theme = mutator_theme();
    let palette = theme.palette();
    let typography = &theme.typography().manager;
    let layout = manager_decision_layout(sidebar, width, content_top);
    skins::on(canvas).card(layout.card, &looks::manager::decision_card(), State::REST);
    let audits = acceptance_paths
        .iter()
        .any(|path| seeddesk_workflow::merge_manager_protocol::is_dependency_audit_path(path));
    let audit_only = audits
        && broker_paths.is_empty()
        && acceptance_paths
            .iter()
            .all(|path| seeddesk_workflow::merge_manager_protocol::is_dependency_audit_path(path));
    let title = if audit_only {
        panel_text("p0179")
    } else {
        match (broker_paths.is_empty(), acceptance_paths.is_empty()) {
            (false, false) => panel_text("p0180"),
            (false, true) => panel_text("p0181"),
            (true, false) => panel_text("p0182"),
            (true, true) => panel_text("p0183"),
        }
    };
    draw_fitted_text(
        canvas,
        font,
        layout.card.x + 15,
        layout.card.y + 26,
        title,
        layout.card.width - 30,
        theme.text(typography.card_title),
        theme.color(palette.manager.decision_card_title),
    );
    let mut paths = if audit_only {
        panel_text("p0184").to_owned()
    } else if broker_paths.len() + acceptance_paths.len() == 1 {
        broker_paths
            .first()
            .or_else(|| acceptance_paths.first())
            .cloned()
            .unwrap_or_default()
    } else {
        repair_decision_path_count(broker_paths, acceptance_paths)
    };
    if audits && !audit_only {
        paths.push_str(panel_text("p0185"));
    }
    draw_fitted_text(
        canvas,
        font,
        layout.card.x + 15,
        layout.card.y + 48,
        &paths,
        layout.card.width - 30,
        theme.text(typography.card_detail),
        theme.color(palette.manager.decision_card_detail),
    );
    for (area, label, color) in [
        // The same colour the chat header's Changes control carries, because
        // this opens the same kind of read-only comparison window it does.
        (
            layout.changes,
            panel_text("p0186"),
            theme.color(palette.header.changes),
        ),
        (
            layout.accept,
            if pending {
                panel_text("p0187")
            } else if audit_only {
                panel_text("p0188")
            } else {
                panel_text("p0189")
            },
            theme.color(palette.manager.accept_unreviewed),
        ),
        (
            layout.solve,
            panel_text("p0190"),
            theme.color(palette.button.action),
        ),
    ] {
        draw_manager_button(
            canvas,
            font,
            &theme,
            area,
            &looks::manager::decision(color),
            label,
            20,
        );
    }
}

/// The card asking the person to confirm young releases or not-established
/// crates before landing, or to decline and open a repair chat.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_manager_dependency_approval(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    width: i32,
    height: i32,
    font: &Font,
    question: &seeddesk_workflow::merge_manager_protocol::DependencyApprovalQuestion,
    content_top: i32,
    approvals_pending: &[bool],
    decline_pending: bool,
    first: usize,
) {
    use seeddesk_workflow::merge_manager_protocol::DependencyApprovalKind;

    let theme = mutator_theme();
    let palette = theme.palette();
    let typography = &theme.typography().manager;
    let card_detail_size = theme.text(typography.card_detail);
    let event_title_size = theme.text(typography.event_title);
    let event_identity_size = theme.text(typography.event_identity);
    let detail_color = theme.color(palette.manager.decision_card_detail);
    let failed_color = theme.color(palette.manager.failed);
    let layout =
        manager_dependency_layout_from(sidebar, width, height, content_top, question, first);
    skins::on(canvas).card(layout.card, &looks::manager::decision_card(), State::REST);
    let header_text_width = layout
        .decline
        .map_or(layout.card.width - 30, |decline| {
            decline.x.saturating_sub(layout.card.x + 27)
        })
        .max(1);
    let title = if question.holding {
        panel_text("manager.dependency.title.holding")
    } else {
        panel_text("manager.dependency.title.early")
    };
    draw_fitted_text(
        canvas,
        font,
        layout.card.x + 15,
        layout.card.y + theme.metric(26),
        title,
        header_text_width,
        theme.text(typography.card_title),
        theme.color(palette.manager.decision_card_title),
    );
    let summary_key = if question.decline_operation_id.is_some() {
        "manager.dependency.summary.declined"
    } else if question.holding {
        "manager.dependency.summary.holding"
    } else {
        "manager.dependency.summary.early"
    };
    let summary = panel_format(summary_key, &[("oid", short_oid(&question.commit_oid))]);
    draw_fitted_text(
        canvas,
        font,
        layout.card.x + 15,
        layout.card.y + theme.metric(48),
        &summary,
        header_text_width,
        card_detail_size,
        detail_color,
    );

    let shown = question.releases.iter().enumerate().skip(layout.first);
    for ((index, release), row_layout) in shown.zip(&layout.rows) {
        skins::on(canvas).card(row_layout.row, &looks::manager::event_row(), State::REST);
        let text_width_budget = row_layout
            .approve
            .map_or(row_layout.row.width.saturating_sub(24), |approve| {
                approve.x.saturating_sub(row_layout.row.x + 24)
            })
            .max(1);
        let kind_base = match release.kind {
            DependencyApprovalKind::YoungRelease => panel_text("manager.dependency.kind.young"),
            DependencyApprovalKind::UnestablishedCrate => {
                panel_text("manager.dependency.kind.unestablished")
            }
        };
        let kind_display = if release.kind == DependencyApprovalKind::UnestablishedCrate
            && !release.criteria.is_empty()
        {
            format!("{kind_base} ({})", release.criteria.join(", "))
        } else {
            kind_base.to_owned()
        };
        let heading = panel_format(
            "manager.dependency.row.heading",
            &[
                ("name", &release.name),
                ("version", &release.version),
                ("ecosystem", &release.ecosystem),
                ("kind", &kind_display),
            ],
        );
        draw_fitted_text(
            canvas,
            font,
            row_layout.row.x + 12,
            row_layout.row.y + theme.metric(18),
            &heading,
            text_width_budget,
            event_title_size,
            theme.color(palette.manager.event_title),
        );
        let digest = panel_format(
            "manager.dependency.row.digest",
            &[("sha256", &release.sha256)],
        );
        draw_fitted_text(
            canvas,
            font,
            row_layout.row.x + 12,
            row_layout.row.y + theme.metric(36),
            &digest,
            text_width_budget,
            event_identity_size,
            detail_color,
        );
        let (seeddesk_line, list_says) = manager_dependency_row_text(release);
        draw_fitted_text(
            canvas,
            font,
            row_layout.row.x + 12,
            row_layout.row.y + theme.metric(52),
            &seeddesk_line,
            text_width_budget,
            card_detail_size,
            detail_color,
        );
        // Only a listed row has the candidate's words, and only an unlisted
        // row has the notice below, so the two never share this line.
        if let Some(list_says) = list_says {
            draw_fitted_text(
                canvas,
                font,
                row_layout.row.x + 12,
                row_layout.row.y + theme.metric(68),
                &list_says,
                text_width_budget,
                event_identity_size,
                detail_color,
            );
        }
        if !release.listed {
            let notice = match release.kind {
                DependencyApprovalKind::YoungRelease => {
                    panel_text("manager.dependency.row.unlisted_young")
                }
                DependencyApprovalKind::UnestablishedCrate => {
                    panel_text("manager.dependency.row.unlisted_unestablished")
                }
            };
            draw_fitted_text(
                canvas,
                font,
                row_layout.row.x + 12,
                row_layout.row.y + theme.metric(68),
                notice,
                text_width_budget,
                event_identity_size,
                failed_color,
            );
        }
        if let Some(area) = row_layout.approve {
            let pending = approvals_pending.get(index).copied().unwrap_or(false);
            let color = theme.color(palette.manager.accept_unreviewed);
            draw_manager_button(
                canvas,
                font,
                &theme,
                area,
                &looks::manager::decision(color),
                if pending {
                    panel_text("manager.dependency.approving")
                } else {
                    panel_text("manager.dependency.approve")
                },
                16,
            );
        }
    }

    draw_scrollbar(canvas, layout.scrollbar());
    if let Some(more_top) = layout.more_top {
        let more = panel_format(
            "manager.dependency.more",
            &[
                ("first", &(layout.first + 1).to_string()),
                ("last", &(layout.first + layout.rows.len()).to_string()),
                ("total", &question.releases.len().to_string()),
            ],
        );
        draw_fitted_text(
            canvas,
            font,
            layout.card.x + 15,
            more_top,
            &more,
            layout.card.width - 30,
            card_detail_size,
            detail_color,
        );
    }

    for (index, refusal) in question.refusals.iter().enumerate() {
        let y = layout.refusals_top
            + i32::try_from(index)
                .unwrap_or(i32::MAX)
                .saturating_mul(manager_dependency_refusal_height())
            + theme.metric(15);
        draw_fitted_text(
            canvas,
            font,
            layout.card.x + 15,
            y,
            refusal,
            layout.card.width - 30,
            card_detail_size,
            failed_color,
        );
    }

    if let Some(area) = layout.decline {
        let color = theme.color(palette.button.action);
        draw_manager_button(
            canvas,
            font,
            &theme,
            area,
            &looks::manager::decision(color),
            if decline_pending {
                panel_text("manager.dependency.declining")
            } else {
                panel_text("manager.dependency.decline")
            },
            16,
        );
    }
}

fn render_manager_entry_detail(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    width: i32,
    height: i32,
    font: &Font,
    detail: &ManagerEntryDetail,
    content_top: i32,
) {
    let theme = mutator_theme();
    let palette = theme.palette();
    let typography = &theme.typography().manager;
    let detail_size = theme.text(typography.detail);
    let line_height = theme.metric(theme.spacing().manager.detail_line_height);
    let back = manager_back_area(sidebar, width, content_top);
    draw_skinned_button(
        canvas,
        font,
        back,
        &looks::manager::back(),
        State::REST,
        back.y + 19,
        panel_text("p0191"),
        theme.text(typography.back_label),
        theme.color(palette.button.on_plain),
    );
    let layout = manager_detail_layout(sidebar, width, height, content_top);
    skins::on(canvas).card(layout.body, &looks::manager::reading_pane(), State::REST);
    let first = layout.clamped(font, detail, detail.scroll);
    let detail_color = theme.color(palette.manager.detail);
    for (row, drawn) in layout.rendered(font, detail, first).iter().enumerate() {
        let Some(line) = detail.lines.get(drawn.line) else {
            continue;
        };
        let top = layout.row_top(row);
        if let Some(selected) = detail
            .selection
            .and_then(|selection| selection.line_range(drawn.line, line))
        {
            let visible = selected.start.max(drawn.range.start)..selected.end.min(drawn.range.end);
            if visible.start < visible.end {
                let column =
                    |byte: usize| text_width(font, &line[drawn.range.start..byte], detail_size);
                let start = column(visible.start);
                let end = column(visible.end);
                fill_selection(
                    canvas,
                    layout.text_left() + start.round() as i32,
                    top,
                    (end - start).round() as i32,
                    line_height,
                );
            }
        }
        draw_text(
            canvas,
            font,
            layout.text_left(),
            top + detail_size as i32,
            &line[drawn.range.clone()],
            detail_size,
            detail_color,
        );
    }
    if detail.mode == ManagerDetailMode::Held && detail.newer_output {
        draw_text(
            canvas,
            font,
            layout.text_left(),
            layout.body.y + layout.body.height - 8,
            panel_text("p0192"),
            detail_size,
            theme.color(palette.manager.newer_output),
        );
    }
    draw_scrollbar(canvas, layout.scrollbar(font, detail, detail.scroll));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    #[test]
    fn an_instruction_names_the_first_conflicts_and_counts_the_rest() {
        let paths = (0..MERGE_CONFLICT_PATHS_NAMED + 5)
            .map(|index| format!("src/file-{index}.rs"))
            .collect::<Vec<_>>();
        let merge = IncomingMerge::Conflicted {
            incoming: "a".repeat(40),
            paths: paths.clone(),
        };

        let instruction = merge_instruction(&merge, &canonical_described()).unwrap();

        assert!(instruction.contains("`src/file-0.rs`"));
        assert!(instruction.contains(&format!("`src/file-{}.rs`", MERGE_CONFLICT_PATHS_NAMED - 1)));
        assert!(
            !instruction.contains(&format!("`src/file-{MERGE_CONFLICT_PATHS_NAMED}.rs`")),
            "a list this long stops naming files and says how many are left"
        );
        assert!(instruction.contains("and 5 more"));
        assert!(instruction.contains(&format!("{} files", paths.len())));
        assert!(instruction.contains(short_oid(&"a".repeat(40))));
    }

    #[test]
    fn what_happened_at_an_instant_keeps_a_row_of_its_own() {
        let mut model = MergeManagerModel::default();
        model.apply_event(&test_phase_change(
            1,
            1_725_000_000_000,
            test_working_phase(),
        ));
        model.apply_event(&ManagerEvent {
            event_id: 2,
            timestamp_unix_ms: 1_725_000_000_100,
            kind: ManagerEventKind::Landed {
                oid: "b".repeat(40),
            },
        });
        model.apply_event(&ManagerEvent {
            event_id: 3,
            timestamp_unix_ms: 1_725_000_000_200,
            kind: ManagerEventKind::Diagnostic {
                message: "repair worktree reset".to_owned(),
            },
        });

        let entries = model.entries();
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.title.as_str())
                .collect::<Vec<_>>(),
            vec!["Landed bbbbbbbbbb", "Building and testing"]
        );
        assert!(matches!(
            entries[0].kind,
            ManagerEntryKind::Milestone { event_id: 2 }
        ));
        assert!(
            manager_entry_identity(entries[0]).contains("event 2"),
            "a milestone still names the event it is"
        );
        assert!(
            entries[1]
                .latest_line()
                .is_some_and(|line| line.contains("repair worktree reset")),
            "and what the manager records after it still joins the work it is doing"
        );
    }

    #[test]
    fn a_gate_entry_opens_on_its_log() {
        let directory = TempDir::new().unwrap();
        let output_path = directory.path().join("validation.log");
        seeddesk_atomic_file::write(
            &output_path,
            "Running job rust-tests\nerror: a test failed\n",
        )
        .unwrap();
        let entry = ManagerEntry {
            key: 1,
            kind: ManagerEntryKind::Episode,
            title: "Building and testing".to_owned(),
            title_source: None,
            proposal: None,
            timestamp_unix_ms: 1_725_000_000_000,
            timestamp: "05.08.26 14:32:07".to_owned(),
            outcome: ManagerOutcome::Unreported,
            running: true,
            lines: 1,
            body: vec![ManagerSegment::Child(ManagerChild {
                stream_id: "stream-1".to_owned(),
                label: "validation gate".to_owned(),
                label_source: None,
                output_path: output_path.clone(),
                finished: false,
                lines: VecDeque::from(vec![(1, "Running job rust-tests".to_owned())]),
                highest_sequence: 1,
            })],
        };

        let text = manager_entry_text(&entry).unwrap();
        assert!(text.iter().any(|line| line.contains("raw log")));
        assert!(text.iter().any(|line| line == "error: a test failed"));
    }

    #[test]
    fn an_opened_entry_stops_scrolling_at_its_last_screenful() {
        let font = test_font();
        let layout = ManagerDetailLayout {
            body: Area {
                x: 260,
                y: 206,
                width: 690,
                height: 494,
            },
            text_width: 600,
            rows: 24,
        };
        let lines = (0..40)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>();
        assert_eq!(layout.clamped(&font, &lines, 0), 0);
        assert_eq!(layout.clamped(&font, &lines, 10), 10);
        assert_eq!(
            layout.clamped(&font, &lines, usize::MAX),
            16,
            "the last screenful keeps every one of its lines on screen"
        );
        assert_eq!(
            layout.rendered(&font, &lines, 16).len(),
            24,
            "and it is a full screenful"
        );

        let short = vec!["the whole record".to_owned()];
        assert_eq!(
            layout.clamped(&font, &short, 9),
            0,
            "text that already fits is never scrolled off the top"
        );

        // A line too long for the pane costs the rows it wraps into, so the
        // end of a log of them is still the end.
        let wrapped = vec!["word ".repeat(400); 30];
        let start = layout.last_start(&font, &wrapped);
        assert!(
            start > 24,
            "wrapped lines must not be counted as one row each: {start}"
        );
        assert_eq!(layout.rendered(&font, &wrapped, start).len(), 24);
    }

    #[test]
    fn a_swept_manager_entry_is_addressed_where_its_rows_draw_it() {
        let font = test_font();
        let layout = test_manager_detail_layout();
        let lines = vec![
            "10:31:02  validation failed".to_owned(),
            "          cargo test: 3 failed".to_owned(),
        ];
        let column = |text: &str| {
            f64::from(layout.text_left())
                + f64::from(text_width(&font, text, manager_detail_text_size()))
        };
        let middle_row = f64::from(layout.row_top(1)) + 1.0;
        assert_eq!(
            layout.position_at(
                &font,
                &lines,
                0,
                column("10:31:02"),
                f64::from(layout.row_top(0))
            ),
            Some(TextPosition { line: 0, byte: 8 }),
            "a press lands on the character boundary nearest to it"
        );
        assert_eq!(
            layout.position_at(&font, &lines, 0, column("          cargo"), middle_row),
            Some(TextPosition { line: 1, byte: 15 }),
            "and the second row addresses the second line, indentation counted"
        );
        assert_eq!(
            layout.position_at(&font, &lines, 1, column(""), f64::from(layout.row_top(0))),
            Some(TextPosition { line: 0, byte: 0 }),
            "text that fits stays at the first row when hit-tested, too"
        );
        let scrolled = ManagerDetailLayout { rows: 1, ..layout };
        assert_eq!(
            scrolled.position_at(&font, &lines, 1, column(""), f64::from(scrolled.row_top(0))),
            Some(TextPosition { line: 1, byte: 0 }),
            "a pane read from the second line draws that line in its first row"
        );
        assert_eq!(
            layout.position_at(
                &font,
                &lines,
                0,
                column("10:31"),
                f64::from(layout.body.y) - 40.0
            ),
            Some(TextPosition { line: 0, byte: 5 }),
            "a sweep above the text keeps selecting from its first row"
        );
        assert_eq!(
            layout.position_at(
                &font,
                &lines,
                0,
                0.0,
                f64::from(layout.body.y + layout.body.height) + 40.0
            ),
            Some(TextPosition {
                line: 1,
                byte: lines[1].len()
            }),
            "and a sweep below it reaches the end of the last row on screen"
        );
        assert_eq!(
            layout.position_at(&font, &lines, 0, f64::NAN, middle_row),
            None,
            "a position that is not a number addresses nothing"
        );
        assert_eq!(
            layout.position_at(&font, &[], 0, column(""), middle_row),
            None,
            "and an entry with no lines has nothing to address"
        );
    }

    #[test]
    fn a_list_row_names_the_thing_and_says_how_much_waits_behind_it() {
        let mut model = MergeManagerModel::default();
        model.apply_event(&test_phase_change(
            7,
            1_725_000_000_123,
            ManagerPhase::Validating {
                oid: "a".repeat(40),
                attempt: 1,
                started_unix_ms: 1_725_000_000_123,
                output_path: PathBuf::from("/logs/validation.log"),
                failures_since_merge: 0,
            },
        ));
        model.apply_activity(&test_activity_stream(
            "stream-1",
            1,
            &["cargo test", "test scene::paints ... ok"],
        ));

        let entries = model.entries();
        assert_eq!(entries[0].title, "Building and testing");
        let identity = manager_entry_identity(entries[0]);
        assert!(
            identity.contains("  ·  running  ·  2 lines"),
            "a row says how it is going and how much waits behind it: {identity}"
        );
        assert!(
            !identity.contains("event"),
            "a stretch of work is not one event: {identity}"
        );

        // A milestone is the one entry that is exactly its own text, and a
        // captured failure arrives as one.
        model.push_milestone(
            9,
            "\nvalidation of aaaaaaaaaa failed\n  cargo test: 3 failed\n".to_owned(),
            1_725_000_000_500,
        );
        let entries = model.entries();
        assert_eq!(
            entries[0].title, "validation of aaaaaaaaaa failed",
            "a row shows the first line that carries anything"
        );
        let identity = manager_entry_identity(entries[0]);
        assert!(identity.ends_with("  ·  event 9  ·  2 lines"), "{identity}");
    }

    #[test]
    fn a_proposal_submitted_since_the_last_snapshot_keeps_asking_for_a_fresh_one() {
        let identity = "00000000000000000000000000000011";
        let chat_id = format!("mutator/{identity}/chat-9");
        let mut model = MergeManagerModel::default();

        let mut opening = test_manager_snapshot(ManagerPhase::Idle);
        opening.newest_event_id = 10;
        model.apply_snapshot(&opening);
        assert!(
            !model.snapshot_is_stale(),
            "a snapshot that answers everything seen so far leaves nothing outstanding"
        );

        // Merge untested: the proposal is submitted and then approved. Both
        // events name a proposal no snapshot this window holds has a record
        // for, so neither can be taken in where the sidebar reads it.
        model.apply_event(&ManagerEvent {
            event_id: 11,
            timestamp_unix_ms: 11,
            kind: ManagerEventKind::ProposalSubmitted {
                proposal_id: "proposal-9".to_owned(),
                commit_oid: "c".repeat(40),
            },
        });
        assert!(model.snapshot_is_stale());
        model.apply_event(&ManagerEvent {
            event_id: 12,
            timestamp_unix_ms: 12,
            kind: ManagerEventKind::ProposalStatusChanged {
                proposal_id: "proposal-9".to_owned(),
                status: ProposalStatus::Queued,
            },
        });
        assert!(model.snapshot_is_stale());
        assert_eq!(
            ChatMergeIndicator::for_chat(model.snapshot.as_deref(), identity, false, false),
            None,
            "this is the reported symptom: an approved chat showing no state at all"
        );

        // The manager can answer a refresh from before the event that asked
        // for it. Such a snapshot settles nothing and cannot roll the newer
        // event projection backwards.
        let mut raced = test_manager_snapshot(ManagerPhase::Idle);
        raced.newest_event_id = 11;
        let mut submitted = test_proposal(&chat_id, ProposalStatus::AwaitingApproval);
        submitted.proposal_id = "proposal-9".to_owned();
        raced.proposals = vec![submitted];
        model.apply_snapshot(&raced);
        assert!(
            model.snapshot_is_stale(),
            "a snapshot older than the approval still owes this window the approval"
        );
        assert_eq!(
            ChatMergeIndicator::for_chat(model.snapshot.as_deref(), identity, false, false),
            None,
            "the retained projection still lacks the record, so the row is still bare"
        );

        // The repeated request is answered by a snapshot new enough to carry
        // the approval, and the row finally says where the work stands.
        let mut current = test_manager_snapshot(ManagerPhase::Idle);
        current.newest_event_id = 12;
        let mut queued = test_proposal(&chat_id, ProposalStatus::Queued);
        queued.proposal_id = "proposal-9".to_owned();
        current.proposals = vec![queued];
        model.apply_snapshot(&current);
        assert!(!model.snapshot_is_stale());
        assert_eq!(
            ChatMergeIndicator::for_chat(model.snapshot.as_deref(), identity, false, false),
            Some(ChatMergeIndicator::Queued)
        );

        // Once the proposal has a record, an ordinary status change is taken
        // in where it stands and asks for nothing.
        model.apply_event(&ManagerEvent {
            event_id: 13,
            timestamp_unix_ms: 13,
            kind: ManagerEventKind::ProposalStatusChanged {
                proposal_id: "proposal-9".to_owned(),
                status: ProposalStatus::Integrated {
                    integration_oid: "i".repeat(40),
                },
            },
        });
        assert!(!model.snapshot_is_stale());
        assert_eq!(
            ChatMergeIndicator::for_chat(model.snapshot.as_deref(), identity, false, false),
            Some(ChatMergeIndicator::Merged)
        );
    }

    #[test]
    fn a_raced_pre_conflict_snapshot_cannot_flash_the_attention_state() {
        let identity = "00000000000000000000000000000076";
        let chat_id = format!("mutator/{identity}/chat-9");
        let mut model = MergeManagerModel::default();
        let mut before_approval = test_manager_snapshot(ManagerPhase::Idle);
        before_approval.newest_event_id = 10;
        before_approval.proposals = vec![test_proposal(&chat_id, ProposalStatus::AwaitingApproval)];
        model.apply_snapshot(&before_approval);

        model.apply_event(&ManagerEvent {
            event_id: 11,
            timestamp_unix_ms: 11,
            kind: ManagerEventKind::ProposalStatusChanged {
                proposal_id: "proposal-1".to_owned(),
                status: ProposalStatus::Queued,
            },
        });
        model.apply_event(&ManagerEvent {
            event_id: 12,
            timestamp_unix_ms: 12,
            kind: ManagerEventKind::ProposalStatusChanged {
                proposal_id: "proposal-1".to_owned(),
                status: ProposalStatus::Conflict {
                    repositories: Vec::new(),
                    operation_id: "11111111-2222-4333-8444-555555555555".to_owned(),
                    integration_oid: "a".repeat(40),
                    notice: None,
                },
            },
        });

        let conflict_state = ChatAttentionState {
            merge: ChatMergeIndicator::for_chat(model.snapshot.as_deref(), identity, false, false),
            ..WAITING_CHAT
        };
        assert_eq!(conflict_state.merge, Some(ChatMergeIndicator::Conflict));
        assert_eq!(
            attention_level([conflict_state].into_iter()),
            AttentionLevel::Quiet,
            "Conflict is automatic work in the chat, not a call for its human"
        );

        // A refresh already in flight can have captured the pre-approval
        // snapshot before either status event, then arrive on the frontend's
        // channel after both. The live Conflict event remains authoritative.
        model.apply_snapshot(&before_approval);
        let after_race = ChatAttentionState {
            merge: ChatMergeIndicator::for_chat(model.snapshot.as_deref(), identity, false, false),
            ..WAITING_CHAT
        };
        assert_eq!(after_race.merge, Some(ChatMergeIndicator::Conflict));
        assert_eq!(
            attention_level([after_race].into_iter()),
            AttentionLevel::Quiet,
            "an older refresh must never make the attention feed flash between Conflict snapshots"
        );
    }

    #[test]
    fn a_landing_event_cannot_flash_the_attention_state_before_the_chat_marker_is_stored() {
        let identity = "00000000000000000000000000000077";
        let chat_id = format!("mutator/{identity}/chat-9");
        let mut model = MergeManagerModel::default();
        let mut integrated = test_manager_snapshot(ManagerPhase::Idle);
        integrated.newest_event_id = 10;
        integrated.proposals = vec![test_proposal(
            &chat_id,
            ProposalStatus::Integrated {
                integration_oid: "i".repeat(40),
            },
        )];
        model.apply_snapshot(&integrated);

        let before = ChatAttentionState {
            merge: ChatMergeIndicator::for_chat(model.snapshot.as_deref(), identity, false, false),
            ..WAITING_CHAT
        };
        assert_eq!(before.merge, Some(ChatMergeIndicator::Merged));
        assert_eq!(attention_level([before].into_iter()), AttentionLevel::Quiet);

        // The manager publishes this event before the frontend has fetched
        // the snapshot which writes the durable per-chat landing marker. Its
        // retained proposal is already authoritative for that interval.
        model.apply_event(&ManagerEvent {
            event_id: 11,
            timestamp_unix_ms: 11,
            kind: ManagerEventKind::ProposalStatusChanged {
                proposal_id: "proposal-1".to_owned(),
                status: ProposalStatus::Landed {
                    canonical_oid: "c".repeat(40),
                },
            },
        });
        let between_event_and_marker = ChatAttentionState {
            merge: ChatMergeIndicator::for_chat(model.snapshot.as_deref(), identity, false, false),
            ..WAITING_CHAT
        };
        assert_eq!(
            between_event_and_marker.merge,
            Some(ChatMergeIndicator::Canon),
            "the live landing must bridge the durable marker written by the following snapshot"
        );
        assert_eq!(
            attention_level([between_event_and_marker].into_iter()),
            AttentionLevel::Quiet,
            "landing cannot briefly turn a settled chat back into an unanswered one"
        );
    }

    #[test]
    fn the_merge_manager_list_scrolls_the_way_every_other_list_does() {
        let entries = 40;
        // Positive scroll deltas (wheel down or Down key) must advance to older history entries,
        // matching the scroll direction of the sidebar and opened entry.
        let stepped = scrolled_history_offset(0, entries, 1);
        assert_eq!(stepped, 1, "scrolling down must reach the older entry");
        assert_eq!(
            scrolled_history_offset(stepped, entries, -1),
            0,
            "scrolling back up must return to the newest entry"
        );
        assert_eq!(
            scrolled_history_offset(3, entries, -8),
            0,
            "a page up from near the top stops at the newest entry"
        );
        assert_eq!(
            scrolled_history_offset(entries - 2, entries, 8),
            entries - 1,
            "a page down stops at the last entry the list holds"
        );
        assert_eq!(
            scrolled_history_offset(0, 0, 1),
            0,
            "an empty list has nothing to scroll to"
        );
    }
}
