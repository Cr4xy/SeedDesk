//! Full-plan overlay (Plan and Activity pages); lines are a pure function of the chat's
//! plan/records and are invalidated whenever underlying state moves so stale plans are never shown.

use super::*;
use crate::plan::finish::{FinishStep, StepState};
use crate::plan::{effective_status, Item, Plan, SectionKind, Status};
use crate::try_selected_lines_text;
use crate::ui::view::panels_localization::{format as panel_format, text as panel_text};
use crate::SCROLLBAR_GRIP;
use anyhow::Result;
use seeddesk_ui::appearance::metric;
use std::collections::HashMap;
use std::ops::Range;

#[cfg(test)]
mod tests;

const PLAN_VIEW_CARD_MAX_WIDTH: i32 = 980;
const PLAN_VIEW_MARGIN: i32 = 24;
const PLAN_VIEW_PADDING: i32 = 18;
pub(crate) const PLAN_VIEW_WHEEL_ROWS: i32 = 3;
/// The longest query the card's find field takes: a search for words, never
/// for a document.
pub(crate) const MAX_PLAN_VIEW_FIND_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PlanViewPage {
    #[default]
    Plan,
    /// Every change of every item, newest first.
    Activity,
}

impl PlanViewPage {
    pub(crate) const ALL: [Self; 2] = [Self::Plan, Self::Activity];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Plan => panel_text("plan.view.page_plan"),
            Self::Activity => panel_text("plan.view.page_activity"),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PlanViewFind {
    pub(crate) query: Editor,
    pub(crate) current: usize,
}

/// One chat's open plan card. What it shows is read live from the chat's
/// plan; this is only where the reader is in it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PlanViewPanel {
    /// The chat the card was opened on. It closes rather than following the
    /// reader to another chat's plan.
    pub(crate) chat: String,
    pub(crate) page: PlanViewPage,
    /// The first row shown, counted in wrapped rows of the page.
    pub(crate) scroll: usize,
    /// What the reader swept out of the page, counted in the page's lines
    /// rather than in the rows they wrap into, so it survives a resize.
    pub(crate) selection: Option<LineSelection>,
    /// The item the card was opened at, which it scrolls to the first time it
    /// is laid out.
    pub(crate) reveal: Option<String>,
    pub(crate) find: Option<PlanViewFind>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlanViewTone {
    Section,
    Text,
    Dim,
    Faint,
    Verified,
    Attention,
    Link,
}

/// Unwrapped logical line; selection and clipboard use these instead of wrapped rows so copied
/// paragraphs stay intact across wraps and resizes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlanViewLine {
    pub(crate) text: String,
    pub(crate) tone: PlanViewTone,
    /// 0 for a section's line, 1 for an item's own, 2 for what it says under
    /// that.
    pub(crate) indent: u8,
    pub(crate) glyph: Option<Status>,
    pub(crate) item: Option<String>,
    pub(crate) chat: Option<String>,
    /// The item changed since the reader last had this chat open.
    pub(crate) changed: bool,
    pub(crate) small: bool,
}

impl PlanViewLine {
    fn new(text: impl Into<String>, tone: PlanViewTone, indent: u8) -> Self {
        Self {
            text: text.into(),
            tone,
            indent,
            glyph: None,
            item: None,
            chat: None,
            changed: false,
            small: indent >= 2,
        }
    }

    fn blank() -> Self {
        Self::new(String::new(), PlanViewTone::Text, 0)
    }

    fn of(mut self, item: &str) -> Self {
        self.item = Some(item.to_owned());
        self
    }
}

pub(crate) struct PlanViewContext<'a> {
    pub(crate) child: &'a dyn Fn(&str) -> Option<CardChild>,
    pub(crate) clock: &'a dyn Fn(u64) -> String,
    pub(crate) marks_since: Option<u64>,
}

pub(crate) fn plan_view_title(plan: &Plan) -> String {
    if plan.title.is_empty() {
        panel_text("p0631").to_owned()
    } else {
        plan.title.clone()
    }
}

pub(crate) fn plan_view_subtitle(plan: &Plan, context: &PlanViewContext<'_>) -> String {
    let summary = plan.summary(&|chat| (context.child)(chat).map(|child| child.view));
    panel_format(
        "plan.view.subtitle",
        &[
            ("summary", &crate::plan_summary_label(&summary)),
            ("time", &(context.clock)(plan.updated_unix_ms)),
        ],
    )
}

pub(crate) fn plan_view_lines(
    plan: &Plan,
    finish: &[FinishStep],
    page: PlanViewPage,
    context: &PlanViewContext<'_>,
) -> Vec<PlanViewLine> {
    let mut children = HashMap::new();
    for identity in crate::plan_bound_identities(plan) {
        children
            .entry(identity)
            .or_insert_with(|| (context.child)(identity));
    }
    let children = &children;
    let child = move |chat: &str| -> Option<&CardChild> { children.get(chat)?.as_ref() };
    let status_of = |item: &Item| {
        let view = item.child.as_deref().and_then(child);
        effective_status(item, view.map(|child| &child.view))
    };
    match page {
        PlanViewPage::Plan => plan_page(plan, finish, context, &child, &status_of),
        PlanViewPage::Activity => activity_page(plan, context, &child, &status_of),
    }
}

fn plan_page<'c>(
    plan: &Plan,
    finish: &[FinishStep],
    context: &PlanViewContext<'_>,
    child: &dyn Fn(&str) -> Option<&'c CardChild>,
    status_of: &dyn Fn(&Item) -> Status,
) -> Vec<PlanViewLine> {
    let clock = context.clock;
    let mut standings = HashMap::new();
    for (_, item) in plan.items() {
        standings
            .entry(item.id.as_str())
            .or_insert_with(|| status_of(item));
    }
    let mut lines = Vec::new();
    for section in &plan.sections {
        if !lines.is_empty() {
            lines.push(PlanViewLine::blank());
        }
        let mut done = 0;
        let mut total = 0;
        for item in &section.items {
            match status_of(item) {
                Status::Dropped => continue,
                Status::Done => done += 1,
                _ => {}
            }
            total += 1;
        }
        let mut heading = panel_format(
            "plan.view.section",
            &[
                ("id", &section.id),
                ("title", &section.title),
                ("done", &done.to_string()),
                ("total", &total.to_string()),
            ],
        );
        if section.kind == SectionKind::Wave {
            heading.push_str(panel_text("p0638"));
        }
        if let Some(after) = &section.after {
            heading.push_str(&panel_format("plan.view.after", &[("id", after)]));
        }
        lines.push(PlanViewLine::new(heading, PlanViewTone::Section, 0));
        for item in &section.items {
            let status = status_of(item);
            let mut own = PlanViewLine::new(
                format!("{}  {}", item.id, item.title),
                match status {
                    Status::Done => PlanViewTone::Dim,
                    Status::Dropped => PlanViewTone::Faint,
                    _ => PlanViewTone::Text,
                },
                1,
            )
            .of(&item.id);
            own.glyph = Some(status);
            own.changed = context
                .marks_since
                .is_some_and(|since| item.changed_unix_ms > since);
            lines.push(own);
            for detail in item.detail.lines() {
                lines.push(PlanViewLine::new(detail, PlanViewTone::Text, 2).of(&item.id));
            }
            if !item.note.is_empty() {
                let (key, tone) = match item.status {
                    Status::Done => ("plan.view.evidence", PlanViewTone::Dim),
                    Status::Blocked => ("plan.view.reason", PlanViewTone::Attention),
                    _ => ("plan.view.reason", PlanViewTone::Dim),
                };
                for (index, note) in item.note.lines().enumerate() {
                    let text = if index == 0 {
                        panel_format(key, &[("note", note)])
                    } else {
                        note.to_owned()
                    };
                    lines.push(PlanViewLine::new(text, tone, 2).of(&item.id));
                }
            }
            if let Some(commit) = &item.commit {
                lines.push(
                    PlanViewLine::new(
                        panel_format("plan.view.commit", &[("commit", commit)]),
                        PlanViewTone::Verified,
                        2,
                    )
                    .of(&item.id),
                );
            }
            if !item.depends_on.is_empty() {
                let needs = item
                    .depends_on
                    .iter()
                    .map(|name| {
                        let standing = standings
                            .get(name.as_str())
                            .map_or(panel_text("p0626"), |status| {
                                crate::plan_status_words(*status)
                            });
                        format!("{name} ({standing})")
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                lines.push(
                    PlanViewLine::new(
                        panel_format("plan.view.depends", &[("items", &needs)]),
                        PlanViewTone::Dim,
                        2,
                    )
                    .of(&item.id),
                );
            }
            if let Some(identity) = &item.child {
                let words = child(identity).map_or_else(
                    || panel_text("plan.view.chat_unreadable").to_owned(),
                    crate::child_card_note,
                );
                let mut line = PlanViewLine::new(
                    panel_format("plan.view.done_by", &[("chat", &words)]),
                    PlanViewTone::Link,
                    2,
                )
                .of(&item.id);
                line.chat = Some(identity.clone());
                lines.push(line);
            }
            if let Some(timing) = item_timing(item, status, clock) {
                lines.push(PlanViewLine::new(timing, PlanViewTone::Dim, 2).of(&item.id));
            }
            for (index, change) in item.history.iter().enumerate() {
                let mut text = if index == 0 && change.at_unix_ms == item.added_unix_ms {
                    panel_format(
                        "plan.view.history_added",
                        &[
                            ("time", &clock(change.at_unix_ms)),
                            ("status", crate::plan_status_words(change.status)),
                        ],
                    )
                } else {
                    panel_format(
                        "plan.view.history",
                        &[
                            ("time", &clock(change.at_unix_ms)),
                            ("status", crate::plan_status_words(change.status)),
                        ],
                    )
                };
                if let Some(note) = change.note.lines().next().filter(|note| !note.is_empty()) {
                    text.push_str(" — ");
                    text.push_str(note);
                }
                lines.push(PlanViewLine::new(text, PlanViewTone::Faint, 2).of(&item.id));
            }
            if let Some((at, standing)) = child_change(item, status, child) {
                let time = at.map_or_else(|| panel_text("plan.view.now").to_owned(), clock);
                lines.push(
                    PlanViewLine::new(
                        panel_format(
                            "plan.view.history_child",
                            &[
                                ("time", &time),
                                ("status", crate::plan_status_words(status)),
                                ("standing", standing),
                            ],
                        ),
                        PlanViewTone::Faint,
                        2,
                    )
                    .of(&item.id),
                );
            }
        }
    }
    if !finish.is_empty() {
        if !lines.is_empty() {
            lines.push(PlanViewLine::blank());
        }
        lines.push(PlanViewLine::new(
            panel_text("p0643"),
            PlanViewTone::Section,
            0,
        ));
        for step in finish {
            let mut text = if step.label == "Review completed" {
                panel_text("review_completed").to_owned()
            } else {
                step.label.to_owned()
            };
            if !step.note.is_empty() {
                text.push_str(": ");
                text.push_str(&step.note);
            }
            let mut line = PlanViewLine::new(
                text,
                match step.state {
                    StepState::Waiting => PlanViewTone::Dim,
                    StepState::Attention => PlanViewTone::Attention,
                    StepState::Running | StepState::Done => PlanViewTone::Text,
                },
                1,
            );
            line.glyph = Some(match step.state {
                StepState::Waiting => Status::Todo,
                StepState::Running => Status::Doing,
                StepState::Attention => Status::Blocked,
                StepState::Done => Status::Done,
            });
            lines.push(line);
        }
    }
    lines
}

/// Start, finish, and duration from an item's own history; items ticked without ever being started
/// have no start time to measure from.
pub(crate) fn item_timing(
    item: &Item,
    status: Status,
    clock: &dyn Fn(u64) -> String,
) -> Option<String> {
    let started = item
        .history
        .iter()
        .find(|change| change.status == Status::Doing)
        .map(|change| change.at_unix_ms);
    let finished = item
        .history
        .iter()
        .rev()
        .find(|change| change.status == Status::Done)
        .map(|change| change.at_unix_ms)
        .filter(|_| item.status == Status::Done);
    match (started, finished) {
        (Some(started), Some(finished)) if finished >= started => Some(panel_format(
            "plan.view.took",
            &[
                ("started", &clock(started)),
                ("finished", &clock(finished)),
                (
                    "duration",
                    &plan_duration_label(finished.saturating_sub(started)),
                ),
            ],
        )),
        (_, Some(finished)) => Some(panel_format(
            "plan.view.finished",
            &[("finished", &clock(finished))],
        )),
        (Some(started), None) if status == Status::Doing => Some(panel_format(
            "plan.view.working_since",
            &[("started", &clock(started))],
        )),
        _ => None,
    }
}

fn plan_duration_label(milliseconds: u64) -> String {
    let minutes = milliseconds / 60_000;
    match (minutes / 60, minutes % 60) {
        (0, 0) => panel_text("p0554").to_owned(),
        (0, 1) => "1 min".to_owned(),
        (0, minutes) => format!("{minutes} min"),
        (hours, 0) => format!("{hours} h"),
        (hours, minutes) => format!("{hours} h {minutes} min"),
    }
}

/// For child-bound items (whose history only records creation since coordinator ticks don't move
/// them), returns when the chat reported (None if unreported) and its current standing when chat
/// status differs from recorded status.
fn child_change<'c>(
    item: &Item,
    status: Status,
    child: &dyn Fn(&str) -> Option<&'c CardChild>,
) -> Option<(Option<u64>, &'static str)> {
    let bound = child(item.child.as_deref()?)?;
    (status != item.status).then(|| {
        (
            bound.view.reported_unix_ms,
            crate::child_standing_words(&bound.view.standing),
        )
    })
}

struct Event<'a> {
    /// `None` for what a bound chat is doing now, which no moment of its
    /// own records.
    at_unix_ms: Option<u64>,
    item: &'a Item,
    status: Status,
    note: &'a str,
    added: bool,
    standing: Option<&'static str>,
}

fn activity_page<'c>(
    plan: &Plan,
    context: &PlanViewContext<'_>,
    child: &dyn Fn(&str) -> Option<&'c CardChild>,
    status_of: &dyn Fn(&Item) -> Status,
) -> Vec<PlanViewLine> {
    let mut events = plan
        .items()
        .flat_map(|(_, item)| {
            item.history
                .iter()
                .enumerate()
                .map(move |(index, change)| Event {
                    at_unix_ms: Some(change.at_unix_ms),
                    item,
                    status: change.status,
                    note: &change.note,
                    added: index == 0 && change.at_unix_ms == item.added_unix_ms,
                    standing: None,
                })
        })
        .collect::<Vec<_>>();
    for (_, item) in plan.items() {
        let status = status_of(item);
        if let Some((at, standing)) = child_change(item, status, child) {
            events.push(Event {
                at_unix_ms: at,
                item,
                status,
                note: "",
                added: false,
                standing: Some(standing),
            });
        }
    }
    // Newest first, what bound chats are doing now ahead of everything;
    // changes made together keep the plan's own order.
    events.sort_by_key(|event| std::cmp::Reverse(event.at_unix_ms.unwrap_or(u64::MAX)));
    if events.is_empty() {
        return vec![PlanViewLine::new(
            panel_text("plan.view.no_activity"),
            PlanViewTone::Dim,
            0,
        )];
    }
    let mut lines = Vec::new();
    for event in events {
        let key = if event.added {
            "plan.view.event_added"
        } else if event.standing.is_some() {
            "plan.view.event_child"
        } else {
            "plan.view.event"
        };
        let time = event.at_unix_ms.map_or_else(
            || panel_text("plan.view.now").to_owned(),
            |at| (context.clock)(at),
        );
        let mut arguments = vec![
            ("time", time.as_str()),
            ("id", event.item.id.as_str()),
            ("status", crate::plan_status_words(event.status)),
            ("title", event.item.title.as_str()),
        ];
        arguments.extend(event.standing.map(|standing| ("standing", standing)));
        let mut line = PlanViewLine::new(
            panel_format(key, &arguments),
            match event.status {
                Status::Blocked => PlanViewTone::Attention,
                Status::Done | Status::Dropped => PlanViewTone::Dim,
                _ => PlanViewTone::Text,
            },
            1,
        )
        .of(&event.item.id);
        line.glyph = Some(event.status);
        line.changed = context
            .marks_since
            .zip(event.at_unix_ms)
            .is_some_and(|(since, at)| at > since);
        lines.push(line);
        for note in event.note.lines() {
            lines.push(PlanViewLine::new(note, PlanViewTone::Dim, 2).of(&event.item.id));
        }
    }
    lines
}

/// Every place `query` stands in `line`, ignoring the case of ASCII letters.
pub(crate) fn plan_view_matches_in(line: &str, query: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    if query.is_empty() {
        return found;
    }
    let mut start = 0;
    while start + query.len() <= line.len() {
        if line.is_char_boundary(start)
            && line
                .get(start..start + query.len())
                .is_some_and(|candidate| candidate.eq_ignore_ascii_case(query))
        {
            found.push(start..start + query.len());
            start += query.len();
        } else {
            start += 1;
        }
    }
    found
}

/// Every match of `query` in `lines`, in reading order, as the line it is on
/// and its bytes there.
pub(crate) fn plan_view_matches(lines: &[PlanViewLine], query: &str) -> Vec<(usize, Range<usize>)> {
    lines
        .iter()
        .enumerate()
        .flat_map(|(index, line)| {
            plan_view_matches_in(&line.text, query)
                .into_iter()
                .map(move |range| (index, range))
        })
        .collect()
}

pub(crate) fn plan_view_selected_text(
    lines: &[PlanViewLine],
    selection: LineSelection,
) -> Result<String> {
    try_selected_lines_text(
        selection,
        lines.iter().map(|line| line.text.as_str()),
        usize::MAX,
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlanViewRow {
    pub(crate) line: usize,
    pub(crate) range: Range<usize>,
    pub(crate) x: i32,
    /// The line's first row, which carries its status mark.
    pub(crate) first: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlanViewLayout {
    pub(crate) card: Area,
    pub(crate) close: Area,
    pub(crate) pages: Vec<(PlanViewPage, Area)>,
    pub(crate) find_button: Area,
    pub(crate) copy: Area,
    pub(crate) find: Option<Area>,
    pub(crate) body: Area,
    pub(crate) rows: Vec<PlanViewRow>,
    pub(crate) row_height: i32,
}

fn plan_view_text_size(theme: &MutatorTheme, line: &PlanViewLine) -> f32 {
    let typography = &theme.typography().plan;
    theme.text(if line.small {
        typography.detail
    } else {
        typography.text
    })
}

fn indent_x(indent: u8) -> i32 {
    match indent {
        0 => 0,
        1 => metric(22),
        _ => metric(44),
    }
}

/// Lay out `lines` in the card a window `width` by `height` shows beside a
/// sidebar `sidebar` wide, under the chat's header, which ends at `top`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_view_layout(
    font: &Font,
    sidebar: i32,
    width: u32,
    height: u32,
    top: i32,
    lines: &[PlanViewLine],
    find_open: bool,
) -> PlanViewLayout {
    let theme = mutator_theme();
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let minimum_card = metric(320);
    let content_left = if width.saturating_sub(sidebar) < minimum_card + PLAN_VIEW_MARGIN * 2 {
        0
    } else {
        sidebar
    };
    let content_width = width.saturating_sub(content_left).max(1);
    let card_width = content_width
        .saturating_sub(PLAN_VIEW_MARGIN * 2)
        .clamp(1, PLAN_VIEW_CARD_MAX_WIDTH);
    // The chat's header stays readable above the card: the card is this
    // chat's, and the header says which chat that is.
    let card_top = top
        .saturating_add(PLAN_VIEW_MARGIN / 2)
        .clamp(0, height / 3);
    let card_height = height.saturating_sub(card_top + PLAN_VIEW_MARGIN).max(1);
    let card = Area {
        x: content_left + (content_width - card_width) / 2,
        y: card_top,
        width: card_width,
        height: card_height,
    };
    let control = metric(28);
    let close = Area {
        x: card.x + card.width - PLAN_VIEW_PADDING - control,
        y: card.y + PLAN_VIEW_PADDING,
        width: control,
        height: control,
    };
    let toolbar_y = card.y + metric(80);
    let mut x = card.x + PLAN_VIEW_PADDING;
    let mut pages = Vec::new();
    let size = theme.text(theme.typography().plan.text);
    for page in PlanViewPage::ALL {
        let button = text_width(font, page.label(), size).ceil() as i32 + metric(24);
        pages.push((
            page,
            Area {
                x,
                y: toolbar_y,
                width: button,
                height: control,
            },
        ));
        x += button + metric(6);
    }
    let right_button = |label: &str, right: i32| {
        let button = text_width(font, label, size).ceil() as i32 + metric(24);
        Area {
            x: right - button,
            y: toolbar_y,
            width: button,
            height: control,
        }
    };
    let copy = right_button(
        panel_text("plan.view.copy"),
        card.x + card.width - PLAN_VIEW_PADDING,
    );
    let find_button = right_button(panel_text("plan.view.find"), copy.x - metric(6));
    let mut body_top = toolbar_y + control + metric(12);
    let find = find_open.then(|| {
        let area = Area {
            x: card.x + PLAN_VIEW_PADDING,
            y: body_top,
            width: card.width.saturating_sub(PLAN_VIEW_PADDING * 2).max(1),
            height: control,
        };
        body_top += control + metric(10);
        area
    });
    let body = Area {
        x: card.x + PLAN_VIEW_PADDING,
        y: body_top,
        width: card.width.saturating_sub(PLAN_VIEW_PADDING * 2).max(1),
        height: (card.y + card.height - PLAN_VIEW_PADDING - body_top).max(0),
    };
    // Reserve scrollbar gutter unconditionally so text wrapping does not depend on scrollbar
    // presence.
    let text_right = body.x + body.width - scrollbar_width() - SCROLLBAR_GRIP * 2;
    let mut rows = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let x = body.x + indent_x(line.indent);
        let room = (text_right - x).max(1);
        let wrapped = wrap_offsets(
            &line.text,
            room as f32,
            character_advance(font, plan_view_text_size(&theme, line)),
        );
        for (row, range) in wrapped.into_iter().enumerate() {
            rows.push(PlanViewRow {
                line: index,
                range,
                x,
                first: row == 0,
            });
        }
    }
    PlanViewLayout {
        card,
        close,
        pages,
        find_button,
        copy,
        find,
        body,
        rows,
        row_height: theme.metric(theme.spacing().plan.row_height),
    }
}

impl PlanViewLayout {
    pub(crate) fn visible_rows(&self) -> usize {
        usize::try_from(self.body.height / self.row_height.max(1))
            .unwrap_or(0)
            .max(1)
    }

    pub(crate) fn max_scroll(&self) -> usize {
        self.rows.len().saturating_sub(self.visible_rows())
    }

    pub(crate) fn row_area(&self, scroll: usize, row: usize) -> Option<Area> {
        let shown = row.checked_sub(scroll)?;
        if shown >= self.visible_rows() || row >= self.rows.len() {
            return None;
        }
        Some(Area {
            x: self.body.x,
            y: self.body.y + i32::try_from(shown).unwrap_or(i32::MAX / 2) * self.row_height,
            width: self.body.width,
            height: self.row_height,
        })
    }

    pub(crate) fn row_at(&self, scroll: usize, position: (f64, f64)) -> Option<usize> {
        let (x, y) = position;
        if !x.is_finite() || !y.is_finite() || !self.body.contains(x, y) {
            return None;
        }
        let shown = ((y - f64::from(self.body.y)) / f64::from(self.row_height.max(1))) as usize;
        let row = scroll + shown;
        self.row_area(scroll, row).map(|_| row)
    }

    pub(crate) fn first_row_of(&self, line: usize) -> Option<usize> {
        self.rows.iter().position(|row| row.line == line)
    }

    pub(crate) fn row_of(&self, line: usize, byte: usize) -> Option<usize> {
        let first = self.first_row_of(line)?;
        let mut found = first;
        for (index, row) in self.rows.iter().enumerate().skip(first) {
            if row.line != line {
                break;
            }
            if row.range.start <= byte {
                found = index;
            }
        }
        Some(found)
    }

    /// The character of the page a position addresses, `scroll` rows down
    /// it. A sweep leaving the body keeps selecting, to the first shown row's
    /// start above it and the last shown row's end below it.
    pub(crate) fn position_at(
        &self,
        font: &Font,
        lines: &[PlanViewLine],
        scroll: usize,
        position: (f64, f64),
    ) -> Option<TextPosition> {
        let (x, y) = position;
        if !x.is_finite() || !y.is_finite() || self.rows.is_empty() {
            return None;
        }
        let first = scroll.min(self.rows.len() - 1);
        let last = (scroll + self.visible_rows())
            .min(self.rows.len())
            .saturating_sub(1)
            .max(first);
        let shown = ((y - f64::from(self.body.y)) / f64::from(self.row_height.max(1))).floor();
        if shown < 0.0 {
            let row = &self.rows[first];
            return Some(TextPosition {
                line: row.line,
                byte: row.range.start,
            });
        }
        let index = scroll.saturating_add(shown as usize);
        if index > last {
            let row = &self.rows[last];
            return Some(TextPosition {
                line: row.line,
                byte: row.range.end,
            });
        }
        let theme = mutator_theme();
        let row = &self.rows[index];
        let line = lines.get(row.line)?;
        let text = line.text.get(row.range.clone()).unwrap_or_default();
        let byte = byte_offset_at_x(
            text,
            (x - f64::from(row.x)) as f32,
            character_advance(font, plan_view_text_size(&theme, line)),
        );
        Some(TextPosition {
            line: row.line,
            byte: row.range.start + byte,
        })
    }

    pub(crate) fn scrollbar(&self, scroll: usize) -> Scrollbar {
        Scrollbar {
            x: self.body.x + self.body.width - scrollbar_width(),
            track_top: self.body.y,
            track_height: self.body.height.max(0),
            total: i64::try_from(self.rows.len()).unwrap_or(i64::MAX),
            visible: i64::try_from(self.visible_rows()).unwrap_or(i64::MAX),
            offset: i64::try_from(scroll).unwrap_or(i64::MAX),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlanViewControl {
    Close,
    Page(PlanViewPage),
    Find,
    Copy,
    FindField,
    /// A line naming a chat, as its row on the page.
    Chat(usize),
    Text,
    /// The card's own space, which keeps the press and does nothing.
    Card,
    /// Anywhere the card covers outside it, which puts it away.
    Outside,
}

pub(crate) fn plan_view_control_at(
    layout: &PlanViewLayout,
    lines: &[PlanViewLine],
    scroll: usize,
    position: (f64, f64),
) -> PlanViewControl {
    let (x, y) = position;
    if !x.is_finite() || !y.is_finite() || !layout.card.contains(x, y) {
        return PlanViewControl::Outside;
    }
    if layout.close.contains(x, y) {
        return PlanViewControl::Close;
    }
    if let Some((page, _)) = layout.pages.iter().find(|(_, area)| area.contains(x, y)) {
        return PlanViewControl::Page(*page);
    }
    if layout.find_button.contains(x, y) {
        return PlanViewControl::Find;
    }
    if layout.copy.contains(x, y) {
        return PlanViewControl::Copy;
    }
    if layout.find.is_some_and(|area| area.contains(x, y)) {
        return PlanViewControl::FindField;
    }
    if let Some(row) = layout.row_at(scroll, position) {
        let line = layout.rows.get(row).and_then(|row| lines.get(row.line));
        if line.is_some_and(|line| line.chat.is_some()) {
            return PlanViewControl::Chat(row);
        }
    }
    if layout.body.contains(x, y) {
        return PlanViewControl::Text;
    }
    PlanViewControl::Card
}

pub(crate) fn plan_view_find_counter(find: &PlanViewFind, matches: usize) -> String {
    if find.query.text().is_empty() {
        String::new()
    } else if matches == 0 {
        panel_text("plan.view.find_none").to_owned()
    } else {
        panel_format(
            "plan.view.find_count",
            &[
                ("current", &(find.current.min(matches - 1) + 1).to_string()),
                ("total", &matches.to_string()),
            ],
        )
    }
}

#[derive(Clone, Copy)]
pub(crate) struct PlanViewPaint<'a> {
    pub(crate) panel: &'a PlanViewPanel,
    pub(crate) title: &'a str,
    pub(crate) subtitle: &'a str,
    pub(crate) lines: &'a [PlanViewLine],
    pub(crate) layout: &'a PlanViewLayout,
    pub(crate) matches: &'a [(usize, Range<usize>)],
    pub(crate) hovered: Option<PlanViewControl>,
    pub(crate) caret_visible: bool,
}

fn tone_color(theme: &MutatorTheme, tone: PlanViewTone) -> Color {
    let palette = theme.palette();
    theme.color(match tone {
        PlanViewTone::Section => palette.plan.heading,
        PlanViewTone::Text => palette.plan.text,
        PlanViewTone::Dim => palette.plan.dim,
        PlanViewTone::Faint => palette.plan.faint,
        PlanViewTone::Verified => palette.status.landed,
        PlanViewTone::Attention => palette.status.attention,
        PlanViewTone::Link => palette.transcript.link,
    })
}

fn status_mark(theme: &MutatorTheme, status: Status) -> (&'static str, Color) {
    let palette = theme.palette();
    match status {
        Status::Todo => ("○", theme.color(palette.plan.dim)),
        Status::Doing => ("▶", theme.color(palette.status.running)),
        Status::Done => ("✓", theme.color(palette.plan.done)),
        Status::Blocked => ("!", theme.color(palette.status.attention)),
        Status::Dropped => ("–", theme.color(palette.plan.faint)),
    }
}

/// Fill the part `range` (bytes of `row`'s line) covers of `row`, drawn at
/// `top`, behind its words.
#[allow(clippy::too_many_arguments)]
fn mark_row_range(
    canvas: &mut Canvas<'_>,
    font: &Font,
    line: &PlanViewLine,
    row: &PlanViewRow,
    size: f32,
    top: i32,
    height: i32,
    range: &Range<usize>,
    fill: &mut dyn FnMut(&mut Canvas<'_>, i32, i32, i32, i32),
) {
    let start = range.start.max(row.range.start);
    let end = range.end.min(row.range.end);
    if start >= end {
        return;
    }
    let before = line.text.get(row.range.start..start).unwrap_or_default();
    let covered = line.text.get(start..end).unwrap_or_default();
    let left = row.x + text_width(font, before, size).round() as i32;
    let width = text_width(font, covered, size).round().max(1.0) as i32;
    fill(canvas, left, top, width, height);
}

pub(crate) fn render_plan_view(
    canvas: &mut Canvas<'_>,
    font: &Font,
    sidebar: i32,
    width: u32,
    height: u32,
    paint: PlanViewPaint<'_>,
) {
    let theme = mutator_theme();
    let palette = theme.palette();
    let typography = &theme.typography().plan;
    let PlanViewPaint {
        panel,
        title,
        subtitle,
        lines,
        layout,
        matches,
        hovered,
        caret_visible,
    } = paint;
    let shade_left = if layout.card.x < sidebar { 0 } else { sidebar };
    let pixel_width = i32::try_from(width).unwrap_or(i32::MAX);
    let pixel_height = i32::try_from(height).unwrap_or(i32::MAX);
    veil_rect(
        canvas,
        shade_left,
        0,
        pixel_width.saturating_sub(shade_left),
        pixel_height,
        theme.veil(palette.card.veil),
    );
    let card = layout.card;
    skins::on(canvas).dialog(card, &looks::card());
    let text_left = card.x + PLAN_VIEW_PADDING;
    let text_room = layout.close.x - metric(8) - text_left;
    let heading_size = theme.text(typography.heading);
    let text_size = theme.text(typography.text);
    let small_size = theme.text(typography.detail);
    let plan_text_color = theme.color(palette.plan.text);
    let plan_dim_color = theme.color(palette.plan.dim);
    draw_fitted_text(
        canvas,
        font,
        text_left,
        card.y + metric(40),
        title,
        text_room,
        heading_size + 4.0,
        theme.color(palette.plan.heading),
    );
    draw_fitted_text(
        canvas,
        font,
        text_left,
        card.y + metric(64),
        subtitle,
        text_room,
        small_size,
        plan_dim_color,
    );
    let draw_toolbar_button =
        |canvas: &mut Canvas<'_>, area: Area, label: &str, is_hovered: bool, selected: bool| {
            skins::on(canvas).menu_item(
                area,
                &looks::menu_item(),
                State::REST.hovered(is_hovered).selected(selected),
            );
            draw_centered_text(
                canvas,
                font,
                area.x + area.width / 2,
                area.y + area.height / 2 + metric(5),
                label,
                text_size,
                plan_text_color,
            );
        };
    for (page, area) in &layout.pages {
        draw_toolbar_button(
            canvas,
            *area,
            page.label(),
            hovered == Some(PlanViewControl::Page(*page)),
            panel.page == *page,
        );
    }
    for (control, area, label) in [
        (
            PlanViewControl::Find,
            layout.find_button,
            panel_text("plan.view.find"),
        ),
        (
            PlanViewControl::Copy,
            layout.copy,
            panel_text("plan.view.copy"),
        ),
    ] {
        draw_toolbar_button(
            canvas,
            area,
            label,
            hovered == Some(control),
            control == PlanViewControl::Find && panel.find.is_some(),
        );
    }
    skins::on(canvas).menu_item(
        layout.close,
        &looks::menu_item(),
        State::REST.hovered(hovered == Some(PlanViewControl::Close)),
    );
    draw_centered_text(
        canvas,
        font,
        layout.close.x + layout.close.width / 2,
        layout.close.y + layout.close.height - metric(7),
        "×",
        heading_size + 4.0,
        plan_dim_color,
    );
    if let (Some(area), Some(find)) = (layout.find, panel.find.as_ref()) {
        skins::on(canvas).field(
            area,
            &looks::transcript::find_field(theme.color(palette.field.fill)),
            State::REST,
        );
        let counter = plan_view_find_counter(find, matches.len());
        let counter_width = text_width(font, &counter, small_size).ceil() as i32;
        let inset = metric(10);
        let baseline = area.y + area.height / 2 + metric(5);
        if !counter.is_empty() {
            draw_text_right_aligned(
                canvas,
                font,
                area.x + area.width - inset,
                baseline,
                &counter,
                small_size,
                if matches.is_empty() {
                    theme.color(palette.transcript.find_no_match)
                } else {
                    plan_dim_color
                },
            );
        }
        let field_room = (area.width - inset * 3 - counter_width).max(1);
        if find.query.text().is_empty() {
            draw_fitted_text(
                canvas,
                font,
                area.x + inset,
                baseline,
                panel_text("plan.view.find_placeholder"),
                field_room,
                text_size,
                theme.color(palette.transcript.find_placeholder),
            );
        }
        crate::ui::paint::text_layout::paint_editor(
            canvas,
            font,
            &find.query,
            Area {
                x: area.x + inset,
                y: area.y + 3,
                width: field_room,
                height: area.height - 6,
            },
            baseline,
            text_size,
            theme.color(palette.field.text),
            caret_visible,
        );
    }
    let current = panel
        .find
        .as_ref()
        .filter(|_| !matches.is_empty())
        .map(|find| find.current.min(matches.len() - 1));
    let row_height = layout.row_height;
    let find_current_color = theme.color(palette.transcript.find_current_match);
    let find_match_color = theme.color(palette.transcript.find_match);
    let running_color = theme.color(palette.status.running);
    for index in panel.scroll..layout.rows.len() {
        let Some(area) = layout.row_area(panel.scroll, index) else {
            break;
        };
        let row = &layout.rows[index];
        let Some(line) = lines.get(row.line) else {
            continue;
        };
        let size = plan_view_text_size(&theme, line);
        let baseline = area.y + row_height / 2 + metric(4);
        let mark_top = baseline - metric(13);
        let mark_height = metric(17);
        // The matches run in reading order: those on this row's line follow
        // one another, found without walking the whole page's.
        let first_match = matches.partition_point(|(match_line, _)| *match_line < row.line);
        for (found, (match_line, range)) in matches.iter().enumerate().skip(first_match) {
            if *match_line != row.line {
                break;
            }
            let color = if current == Some(found) {
                find_current_color
            } else {
                find_match_color
            };
            mark_row_range(
                canvas,
                font,
                line,
                row,
                size,
                mark_top,
                mark_height,
                range,
                &mut |canvas, x, y, width, height| fill_rect(canvas, x, y, width, height, color),
            );
        }
        if let Some(selected) = panel
            .selection
            .and_then(|selection| selection.line_range(row.line, &line.text))
        {
            mark_row_range(
                canvas,
                font,
                line,
                row,
                size,
                mark_top,
                mark_height,
                &selected,
                &mut |canvas, x, y, width, height| fill_selection(canvas, x, y, width, height),
            );
        }
        if row.first {
            if line.changed {
                draw_text(
                    canvas,
                    font,
                    row.x - metric(30),
                    baseline,
                    "•",
                    text_size,
                    running_color,
                );
            }
            if let Some(status) = line.glyph {
                let (glyph, color) = status_mark(&theme, status);
                draw_text(
                    canvas,
                    font,
                    row.x - metric(18),
                    baseline,
                    glyph,
                    text_size,
                    color,
                );
            }
        }
        let text = line.text.get(row.range.clone()).unwrap_or_default();
        let color = tone_color(&theme, line.tone);
        draw_text(canvas, font, row.x, baseline, text, size, color);
        if line.chat.is_some() && hovered == Some(PlanViewControl::Chat(index)) {
            fill_rect(
                canvas,
                row.x,
                baseline + metric(2),
                text_width(font, text, size).ceil() as i32,
                1,
                color,
            );
        }
    }
    if layout.rows.len() > layout.visible_rows() {
        draw_scrollbar(canvas, layout.scrollbar(panel.scroll));
    }
}
