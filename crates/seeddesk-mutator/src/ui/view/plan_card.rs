//! Pure layout/render of the pinned plan card (header, sections, Mutator-ticked Finish line) so
//! measured and drawn heights always match.
//! Claims top conversation rows without overlapping messages and folds inactive sections past the
//! height cap instead of scrolling.

use super::*;
use crate::plan::finish::{FinishStep, StepState};
use crate::plan::{
    effective_status, ChildStanding, ChildView, Plan, PlanSummary, SectionKind, Status,
};
#[cfg(test)]
use crate::themed;
use crate::themed_metric;
use crate::try_selected_lines_text;
use crate::ui::view::panels_localization::{format as panel_format, text as panel_text};
use anyhow::Result;
use seeddesk_ui::appearance::metric;
use std::collections::{BTreeMap, HashMap};

pub(crate) const PLAN_CARD_INSET: i32 = 16;
const PLAN_CARD_TOP_GAP: i32 = 6;
const PLAN_CARD_BOTTOM_GAP: i32 = 6;
const PLAN_CARD_BODY_PADDING: i32 = 6;
/// The most of the conversation's height the card ever takes.
const PLAN_CARD_SHARE: f32 = 0.4;
#[cfg(test)]
pub(crate) fn plan_card_fill_color() -> Color {
    themed(|palette| palette.plan.card)
}

pub(crate) fn plan_card_row_height() -> i32 {
    themed_metric(|spacing| spacing.plan.row_height)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoteTone {
    Plain,
    /// The Mutator checked it: a commit on the chat's branch.
    Verified,
    /// Something waits: a blocked item's reason.
    Attention,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PlanCardRow {
    Section {
        id: String,
        title: String,
        done: usize,
        total: usize,
        wave: bool,
        /// Its items are not listed: finished, or folded to make room.
        folded: bool,
    },
    Item {
        id: String,
        title: String,
        status: Status,
        /// What the row says at its right end, on one line.
        note: String,
        tone: NoteTone,
        /// The note as the plan holds it, every line of it, which the row's
        /// hover card shows where the row has no room for it.
        full_note: String,
        /// The items this open item still waits for.
        needs: Vec<String>,
        /// The chat doing this item, which a press on its name opens.
        child: Option<String>,
        /// The item changed since the person last had this chat open here.
        changed: bool,
    },
    More {
        items: usize,
    },
}

pub(crate) struct PlanCardOptions<'a> {
    pub(crate) folded: bool,
    /// How many body rows there is room for.
    pub(crate) capacity: usize,
    /// The sections the person opened (`true`) or closed (`false`) by
    /// pressing them in this window, which outrank what the card would fold
    /// on its own.
    pub(crate) sections: &'a BTreeMap<String, bool>,
    /// Items whose status changed after this moment carry the changed mark;
    /// `None` marks nothing.
    pub(crate) marks_since: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlanCard {
    pub(crate) title: String,
    pub(crate) summary: PlanSummary,
    /// When the plan last changed, as the reader's clock shows it.
    pub(crate) updated: String,
    pub(crate) folded: bool,
    pub(crate) rows: Vec<PlanCardRow>,
    pub(crate) finish: Vec<FinishStep>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CardChild {
    pub(crate) view: ChildView,
    pub(crate) label: String,
}

/// The most rows the body of a card may take in a conversation band of
/// `band_height`, never fewer than three.
pub(crate) fn plan_card_capacity(band_height: i32, finish: bool) -> usize {
    let theme = mutator_theme();
    let spacing = &theme.spacing().plan;
    let row_height = theme.metric(spacing.row_height);
    let room = (band_height as f32 * PLAN_CARD_SHARE) as i32
        - PLAN_CARD_TOP_GAP
        - PLAN_CARD_BOTTOM_GAP
        - theme.metric(spacing.header_height)
        - PLAN_CARD_BODY_PADDING * 2
        - if finish { row_height } else { 0 };
    usize::try_from(room / row_height.max(1))
        .unwrap_or(0)
        .max(3)
}

fn short(commit: &str) -> &str {
    commit.get(..8).unwrap_or(commit)
}

pub(crate) fn child_standing_words(standing: &ChildStanding) -> &'static str {
    match standing {
        ChildStanding::Working => panel_text("p0622"),
        ChildStanding::Reported => panel_text("p0623"),
        ChildStanding::Reviewed => panel_text("review_completed"),
        ChildStanding::Merged => panel_text("p0624"),
        ChildStanding::Landed => panel_text("child_landed"),
        ChildStanding::ArchivedUnmerged => panel_text("p0625"),
        ChildStanding::Unknown => panel_text("p0626"),
    }
}

pub(crate) fn child_card_note(child: &CardChild) -> String {
    let standing = child_standing_words(&child.view.standing);
    let mut note = match &child.view.plan {
        Some(plan) => format!(
            "{} · {standing} · {}/{}",
            child.label, plan.done, plan.total
        ),
        None => format!("{} · {standing}", child.label),
    };
    // What the child is on now says more about a wave than its count does.
    if let Some(current) = child
        .view
        .plan
        .as_ref()
        .and_then(|plan| plan.current.as_ref())
    {
        note.push_str(" · ");
        note.push_str(&panel_format(
            if current.doing { "p0632" } else { "p0633" },
            &[("value0", &current.id), ("value1", &current.title)],
        ));
    }
    note
}

/// Returns dependencies of `item` not yet done or dropped.
/// `statuses` maps each id to its first-listed item's status so cards with hundreds of items avoid
/// rescanning per dependency.
pub(crate) fn unfinished_needs(
    item: &crate::plan::Item,
    statuses: &HashMap<&str, Status>,
) -> Vec<String> {
    item.depends_on
        .iter()
        .filter(|name| {
            statuses
                .get(name.as_str())
                .is_none_or(|status| status.is_open())
        })
        .cloned()
        .collect()
}

/// The card for `plan`. `child` answers for every chat an item is bound to,
/// and is asked once for each of them however often the card reads it;
/// `clock` writes a moment as the reader's clock shows it.
pub(crate) fn plan_card(
    plan: &Plan,
    child: &dyn Fn(&str) -> Option<CardChild>,
    finish: Vec<FinishStep>,
    clock: &dyn Fn(u64) -> String,
    options: PlanCardOptions<'_>,
) -> PlanCard {
    let PlanCardOptions {
        folded,
        capacity,
        sections: chosen,
        marks_since,
    } = options;
    // The summary, every fold level and every row read the same children,
    // and the window builds a card whenever it lays the conversation out.
    let mut children = HashMap::new();
    for identity in plan_bound_identities(plan) {
        children.entry(identity).or_insert_with(|| child(identity));
    }
    let child = |chat: &str| children.get(chat).and_then(Option::as_ref);
    let views = |chat: &str| child(chat).map(|child| child.view.clone());
    let summary = plan.summary(&views);
    let current_section = summary.current.as_ref().and_then(|current| {
        plan.sections
            .iter()
            .position(|section| section.items.iter().any(|item| item.id == current.id))
    });
    let status_of = |item: &crate::plan::Item| {
        let view = item.child.as_deref().and_then(child);
        effective_status(item, view.map(|child| &child.view))
    };
    let mut statuses = HashMap::new();
    for (_, item) in plan.items() {
        statuses
            .entry(item.id.as_str())
            .or_insert_with(|| status_of(item));
    }
    // Fold more and more until the rows fit: first every section but the
    // one being worked on, then the finished items in that one.
    let build = |level: u8| -> Vec<PlanCardRow> {
        let mut rows = Vec::new();
        for (index, section) in plan.sections.iter().enumerate() {
            let mut done = 0;
            let mut total = 0;
            let mut open = false;
            for item in &section.items {
                match status_of(item) {
                    Status::Dropped => continue,
                    Status::Done => done += 1,
                    _ => open = true,
                }
                total += 1;
            }
            let current = current_section == Some(index);
            // A section the person opened or closed stays as they left it;
            // only the sections nobody chose fold to make room.
            let choice = chosen.get(&section.id).copied();
            let listed = choice.unwrap_or(open && (level == 0 || current));
            rows.push(PlanCardRow::Section {
                id: section.id.clone(),
                title: section.title.clone(),
                done,
                total,
                wave: section.kind == SectionKind::Wave,
                folded: !listed,
            });
            if !listed {
                continue;
            }
            for item in &section.items {
                let status = status_of(item);
                if level >= 2 && !status.is_open() && choice != Some(true) {
                    continue;
                }
                let bound = item.child.as_deref().and_then(child);
                let needs = if status.is_open() {
                    unfinished_needs(item, &statuses)
                } else {
                    Vec::new()
                };
                let first_note_line = item.note.lines().next().unwrap_or_default();
                let (note, tone, full_note) = match (status, bound, &item.commit) {
                    (_, Some(bound), _) => {
                        let note = child_card_note(bound);
                        (note.clone(), NoteTone::Plain, note)
                    }
                    // The evidence an item was ticked with says what was
                    // done; a commit the Mutator found on the branch says
                    // it was checked.
                    (Status::Done, None, Some(commit)) => {
                        let verified = panel_format("p0629", &[("value0", short(commit))]);
                        let note = if first_note_line.is_empty() {
                            verified
                        } else {
                            format!("{first_note_line} · {verified}")
                        };
                        (note, NoteTone::Verified, item.note.clone())
                    }
                    (Status::Done | Status::Dropped, None, None) => (
                        first_note_line.to_owned(),
                        NoteTone::Plain,
                        item.note.clone(),
                    ),
                    (Status::Doing, None, _) => (
                        panel_format("p0630", &[("value0", &clock(item.changed_unix_ms))]),
                        NoteTone::Plain,
                        item.note.clone(),
                    ),
                    (Status::Blocked, None, _) => (
                        first_note_line.to_owned(),
                        NoteTone::Attention,
                        item.note.clone(),
                    ),
                    (Status::Todo, None, _) if !needs.is_empty() => {
                        let note = panel_format("plan.card.needs", &[("items", &needs.join(", "))]);
                        (note.clone(), NoteTone::Plain, note)
                    }
                    _ => (String::new(), NoteTone::Plain, item.note.clone()),
                };
                rows.push(PlanCardRow::Item {
                    id: item.id.clone(),
                    title: item.title.clone(),
                    status,
                    note,
                    tone,
                    full_note,
                    needs,
                    child: item.child.clone(),
                    changed: marks_since.is_some_and(|since| item.changed_unix_ms > since),
                });
            }
        }
        rows
    };
    let mut rows = build(0);
    for level in 1..=2 {
        if rows.len() <= capacity {
            break;
        }
        rows = build(level);
    }
    if rows.len() > capacity {
        let kept = capacity.saturating_sub(1);
        let items = rows[kept..]
            .iter()
            .filter(|row| matches!(row, PlanCardRow::Item { .. }))
            .count();
        rows.truncate(kept);
        rows.push(PlanCardRow::More { items });
    }
    PlanCard {
        title: if plan.title.is_empty() {
            panel_text("p0631").to_owned()
        } else {
            plan.title.clone()
        },
        summary,
        updated: clock(plan.updated_unix_ms),
        folded,
        rows,
        finish,
    }
}

impl PlanCard {
    /// The whole band the card takes off the top of the conversation.
    pub(crate) fn band(&self) -> i32 {
        let theme = mutator_theme();
        let spacing = &theme.spacing().plan;
        let mut height =
            PLAN_CARD_TOP_GAP + theme.metric(spacing.header_height) + PLAN_CARD_BOTTOM_GAP;
        if !self.folded {
            let rows = self.rows.len() + usize::from(!self.finish.is_empty());
            height += PLAN_CARD_BODY_PADDING * 2
                + theme.metric(spacing.row_height) * i32::try_from(rows).unwrap_or(i32::MAX / 64);
        }
        height
    }

    pub(crate) fn area(&self, sidebar: i32, width: i32, top: i32) -> Area {
        Area {
            x: sidebar + PLAN_CARD_INSET,
            y: top + PLAN_CARD_TOP_GAP,
            width: (width - sidebar - PLAN_CARD_INSET * 2).max(1),
            height: self.band() - PLAN_CARD_TOP_GAP - PLAN_CARD_BOTTOM_GAP,
        }
    }

    /// The header line, which folds and unfolds the card.
    pub(crate) fn header(&self, sidebar: i32, width: i32, top: i32) -> Area {
        let theme = mutator_theme();
        let area = self.area(sidebar, width, top);
        Area {
            height: theme.metric(theme.spacing().plan.header_height),
            ..area
        }
    }
}

fn status_glyph(theme: &MutatorTheme, status: Status) -> (&'static str, Color) {
    let palette = theme.palette();
    match status {
        Status::Todo => ("○", theme.color(palette.plan.dim)),
        Status::Doing => ("▶", theme.color(palette.status.running)),
        Status::Done => ("✓", theme.color(palette.plan.done)),
        Status::Blocked => ("!", theme.color(palette.status.attention)),
        Status::Dropped => ("–", theme.color(palette.plan.faint)),
    }
}

fn step_glyph(theme: &MutatorTheme, state: StepState) -> (&'static str, Color) {
    let palette = theme.palette();
    match state {
        StepState::Waiting => ("○", theme.color(palette.plan.dim)),
        StepState::Running => ("▶", theme.color(palette.status.running)),
        StepState::Attention => ("●", theme.color(palette.status.attention)),
        StepState::Done => ("✓", theme.color(palette.plan.done)),
    }
}

fn progress_bar(
    canvas: &mut Canvas<'_>,
    theme: &MutatorTheme,
    x: i32,
    y: i32,
    width: i32,
    done: usize,
    total: usize,
) {
    let height = 4;
    let palette = theme.palette();
    let (filled, color) = if total > 0 && done > 0 {
        let filled = ((width as f32) * (done.min(total) as f32 / total as f32)).round() as i32;
        let color = if done >= total {
            theme.color(palette.status.landed)
        } else {
            theme.color(palette.plan.done)
        };
        (filled.max(height), color)
    } else {
        (0, theme.color(palette.plan.done))
    };
    skins::on(canvas).progress(
        Area {
            x,
            y,
            width,
            height,
        },
        filled,
        &looks::plan::progress(color),
    );
}

/// One text column (number, title, or note) in a card row, joined into the row's line for sweep
/// selection and clipboard copy.
/// Truncated runs show an ellipsis in `drawn` while keeping full `text`; selecting the ellipsis
/// claims the whole run.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PlanCardSegment {
    pub(crate) x: i32,
    /// Where in the row's line this run starts.
    pub(crate) start: usize,
    /// The run as the plan says it.
    pub(crate) text: String,
    /// The run as drawn: all of it, or what there was room for and an
    /// ellipsis.
    pub(crate) drawn: String,
    pub(crate) size: f32,
    pub(crate) color: Color,
    /// A dropped item's title, struck through.
    pub(crate) struck: bool,
}

impl PlanCardSegment {
    /// How many bytes of the run the drawn text shows before its ellipsis.
    fn shown(&self) -> usize {
        if self.truncated() {
            self.drawn.len().saturating_sub('…'.len_utf8())
        } else {
            self.text.len()
        }
    }

    pub(crate) fn truncated(&self) -> bool {
        self.drawn != self.text
    }

    fn end(&self) -> usize {
        self.start + self.text.len()
    }

    fn drawn_width(&self, font: &Font) -> i32 {
        text_width(font, &self.drawn, self.size).ceil() as i32
    }

    /// Where the run's byte `byte` (counted in the run) is drawn.
    fn x_of(&self, font: &Font, byte: usize) -> i32 {
        if byte > self.shown() {
            return self.x + self.drawn_width(font);
        }
        let shown = self.text.get(..byte).unwrap_or_default();
        self.x + text_width(font, shown, self.size).round() as i32
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PlanCardLine {
    pub(crate) area: Area,
    pub(crate) baseline: i32,
    pub(crate) text: String,
    pub(crate) segments: Vec<PlanCardSegment>,
    /// Where the name of the chat doing the item is drawn, which opens it.
    pub(crate) link: Option<Area>,
}

impl PlanCardLine {
    fn push(&mut self, separator: &str, segment: PlanCardSegment) {
        if !self.text.is_empty() {
            self.text.push_str(separator);
        }
        let start = self.text.len();
        self.text.push_str(&segment.text);
        self.segments.push(PlanCardSegment { start, ..segment });
    }

    pub(crate) fn truncated(&self) -> bool {
        self.segments.iter().any(PlanCardSegment::truncated)
    }

    /// The byte of the row's line a horizontal position addresses. Between
    /// runs it is the start of the run to the right, before the first the
    /// line's start, and past the last the line's end.
    pub(crate) fn byte_at(&self, font: &Font, x: f64) -> usize {
        for segment in &self.segments {
            let left = f64::from(segment.x);
            if x < left {
                return segment.start;
            }
            let width = f64::from(segment.drawn_width(font));
            if x < left + width {
                let shown = segment.text.get(..segment.shown()).unwrap_or_default();
                let byte = byte_offset_at_x(
                    shown,
                    (x - left) as f32,
                    character_advance(font, segment.size),
                );
                // Reaching the ellipsis reaches every word it stands for.
                return if segment.truncated() && byte >= shown.len() {
                    segment.end()
                } else {
                    segment.start + byte
                };
            }
        }
        self.text.len()
    }
}

/// Computes layout lines (shared by painting, press/sweep hit-testing, and hover cards) for body
/// rows under `top` plus the trailing Finish line.
/// Returns empty when the card is folded.
pub(crate) fn plan_card_lines(
    font: &Font,
    card: &PlanCard,
    sidebar: i32,
    width: i32,
    top: i32,
) -> Vec<PlanCardLine> {
    if card.folded {
        return Vec::new();
    }
    let theme = mutator_theme();
    let palette = theme.palette();
    let typography = &theme.typography().plan;
    let text_size = theme.text(typography.text);
    let small_size = theme.text(typography.detail);
    let text_color = theme.color(palette.plan.text);
    let dim_color = theme.color(palette.plan.dim);
    let faint_color = theme.color(palette.plan.faint);
    let heading_color = theme.color(palette.plan.heading);
    let area = card.area(sidebar, width, top);
    let header = card.header(sidebar, width, top);
    let row_height = theme.metric(theme.spacing().plan.row_height);
    let right = area.x + area.width - 12;
    let mut lines = Vec::with_capacity(card.rows.len() + 1);
    let mut row_top = header.y + header.height + PLAN_CARD_BODY_PADDING;
    let segment = |x: i32, text: &str, room: i32, size: f32, color: Color| PlanCardSegment {
        x,
        start: 0,
        text: text.to_owned(),
        drawn: fit_text_prefix(font, text, room, size),
        size,
        color,
        struck: false,
    };
    for row in &card.rows {
        let mut line = PlanCardLine {
            area: Area {
                x: area.x,
                y: row_top,
                width: area.width,
                height: row_height,
            },
            baseline: row_top + row_height / 2 + metric(4),
            text: String::new(),
            segments: Vec::new(),
            link: None,
        };
        match row {
            PlanCardRow::Section {
                id,
                title,
                done,
                total,
                wave,
                folded,
            } => {
                let finished = *total > 0 && done == total;
                let id_x = area.x + 30;
                let id_width = text_width(font, id, text_size).ceil() as i32;
                let id_run = segment(id_x, id, id_width, text_size, heading_color);
                let title_x = id_x + id_width + 8;
                let counts = format!("{done}/{total}");
                let counts_width = text_width(font, &counts, small_size).ceil() as i32;
                let mini_x = right - counts_width - 8 - metric(40);
                let mut words = title.clone();
                if *wave {
                    words.push_str(panel_text("p0638"));
                }
                if *folded && !finished && *total > 0 {
                    words.push_str(panel_text("p0639"));
                }
                let title_run = segment(
                    title_x,
                    &words,
                    mini_x - 12 - title_x,
                    text_size,
                    if finished { dim_color } else { text_color },
                );
                let counts_run = segment(
                    right - counts_width,
                    &counts,
                    counts_width,
                    small_size,
                    dim_color,
                );
                line.push(" ", id_run);
                line.push(" ", title_run);
                line.push(" ", counts_run);
            }
            PlanCardRow::Item {
                id,
                title,
                status,
                note,
                tone,
                needs,
                child,
                ..
            } => {
                let id_x = area.x + 46;
                let id_run = segment(id_x, id, metric(26), small_size, faint_color);
                let title_x = id_x + metric(26);
                let note_room = if note.is_empty() {
                    0
                } else {
                    (area.width / 3).min(text_width(font, note, small_size).ceil() as i32 + 4)
                };
                // An item that still waits for others is drawn as quietly as
                // a finished one: it is not the next thing anyone can do.
                let waiting = *status == Status::Todo && !needs.is_empty();
                let title_color = match status {
                    Status::Done => dim_color,
                    Status::Dropped => faint_color,
                    _ if waiting => dim_color,
                    _ => text_color,
                };
                let mut title_run = segment(
                    title_x,
                    title,
                    right - note_room - 12 - title_x,
                    text_size,
                    title_color,
                );
                title_run.struck = *status == Status::Dropped;
                line.push(" ", id_run);
                line.push(" ", title_run);
                if !note.is_empty() {
                    let mut note_run = segment(
                        0,
                        note,
                        note_room,
                        small_size,
                        match tone {
                            NoteTone::Plain => dim_color,
                            NoteTone::Verified => theme.color(palette.status.landed),
                            NoteTone::Attention => theme.color(palette.status.attention),
                        },
                    );
                    note_run.x = right - note_run.drawn_width(font);
                    if child.is_some() {
                        line.link = Some(Area {
                            x: note_run.x,
                            y: row_top,
                            width: right - note_run.x,
                            height: row_height,
                        });
                    }
                    line.push(" — ", note_run);
                }
            }
            PlanCardRow::More { items } => {
                let words = match items {
                    0 => panel_text("p0640").to_owned(),
                    1 => panel_text("p0641").to_owned(),
                    items => panel_format("p0642", &[("items", &format!("{}", items))]),
                };
                line.push(
                    " ",
                    segment(
                        area.x + 30,
                        &words,
                        right - area.x - 30,
                        small_size,
                        dim_color,
                    ),
                );
            }
        }
        lines.push(line);
        row_top += row_height;
    }
    if card.finish.is_empty() {
        return lines;
    }
    // The Finish line: the steps after the plan, which only the Mutator
    // ticks, one beside the next.
    let mut line = PlanCardLine {
        area: Area {
            x: area.x,
            y: row_top,
            width: area.width,
            height: row_height,
        },
        baseline: row_top + row_height / 2 + metric(4),
        text: String::new(),
        segments: Vec::new(),
        link: None,
    };
    let size = small_size;
    let label = panel_text("p0643");
    let mut x = area.x + 14;
    let label_width = text_width(font, label, size).ceil() as i32;
    line.push(" ", segment(x, label, label_width, size, heading_color));
    x += label_width + 14;
    for step in &card.finish {
        if x + 14 >= right {
            break;
        }
        x += 14;
        let mut words = if step.label == "Review completed" {
            panel_text("review_completed").to_owned()
        } else {
            step.label.to_owned()
        };
        if matches!(step.state, StepState::Running | StepState::Attention) && !step.note.is_empty()
        {
            words.push_str(": ");
            words.push_str(&step.note);
        }
        let run = segment(
            x,
            &words,
            right - x,
            size,
            match step.state {
                StepState::Waiting => dim_color,
                StepState::Attention => theme.color(palette.status.attention),
                StepState::Running | StepState::Done => text_color,
            },
        );
        x += run.drawn_width(font) + 16;
        line.push(" · ", run);
    }
    lines.push(line);
    lines
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PlanCardChrome {
    pub(crate) header_hovered: bool,
    pub(crate) hovered_row: Option<usize>,
    pub(crate) link_hovered: bool,
    pub(crate) selection: Option<LineSelection>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlanCardPress {
    /// A section row, which opens or closes that section.
    Section(usize),
    /// An item row, which opens the whole plan at that item.
    Item(usize),
    /// The name of the chat doing an item, which opens that chat.
    Chat(usize),
    /// The row saying what the card had no room for, which opens the whole
    /// plan.
    More,
}

pub(crate) fn plan_card_press(
    card: &PlanCard,
    lines: &[PlanCardLine],
    position: (f64, f64),
) -> Option<PlanCardPress> {
    let (x, y) = position;
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let (index, line) = lines
        .iter()
        .enumerate()
        .find(|(_, line)| line.area.contains(x, y))?;
    match card.rows.get(index)? {
        PlanCardRow::Section { .. } => Some(PlanCardPress::Section(index)),
        PlanCardRow::Item { .. } if line.link.is_some_and(|link| link.contains(x, y)) => {
            Some(PlanCardPress::Chat(index))
        }
        PlanCardRow::Item { .. } => Some(PlanCardPress::Item(index)),
        PlanCardRow::More { .. } => Some(PlanCardPress::More),
    }
}

/// The character of the card's text a position addresses, for a sweep. Above
/// the first row it is the start of the first, and below the last the end of
/// the last, so a sweep leaving the card keeps selecting.
pub(crate) fn plan_card_text_position(
    font: &Font,
    lines: &[PlanCardLine],
    position: (f64, f64),
) -> Option<TextPosition> {
    let (x, y) = position;
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let first = lines.first()?;
    let last = lines.last()?;
    if y < f64::from(first.area.y) {
        return Some(TextPosition { line: 0, byte: 0 });
    }
    let line = lines
        .iter()
        .position(|line| y < f64::from(line.area.y + line.area.height));
    let Some(line) = line else {
        return Some(TextPosition {
            line: lines.len() - 1,
            byte: last.text.len(),
        });
    };
    Some(TextPosition {
        line,
        byte: lines[line].byte_at(font, x),
    })
}

pub(crate) fn plan_card_selected_text(
    lines: &[PlanCardLine],
    selection: LineSelection,
) -> Result<String> {
    try_selected_lines_text(
        selection,
        lines.iter().map(|line| line.text.as_str()),
        usize::MAX,
    )
}

/// What the hover card over body row `row` says, when the row had no room
/// for all of it: what the row is, and its words whole.
pub(crate) fn plan_card_hover_text(
    card: &PlanCard,
    lines: &[PlanCardLine],
    row: usize,
) -> Option<(String, String)> {
    if !lines.get(row)?.truncated() {
        return None;
    }
    match card.rows.get(row)? {
        PlanCardRow::Item {
            id,
            title,
            status,
            full_note,
            ..
        } => {
            let heading = format!("{id} · {}", plan_status_words(*status));
            let mut detail = title.clone();
            if !full_note.is_empty() {
                detail.push('\n');
                detail.push_str(full_note);
            }
            Some((heading, detail))
        }
        PlanCardRow::Section { id, title, .. } => Some((id.clone(), title.clone())),
        PlanCardRow::More { .. } => None,
    }
}

pub(crate) fn plan_status_words(status: Status) -> &'static str {
    match status {
        Status::Todo => panel_text("plan.status.todo"),
        Status::Doing => panel_text("plan.status.doing"),
        Status::Done => panel_text("plan.status.done"),
        Status::Blocked => panel_text("plan.status.blocked"),
        Status::Dropped => panel_text("plan.status.dropped"),
    }
}

fn draw_plan_card_selection(
    canvas: &mut Canvas<'_>,
    font: &Font,
    line: &PlanCardLine,
    index: usize,
    selection: LineSelection,
) {
    let Some(range) = selection.line_range(index, &line.text) else {
        return;
    };
    let top = line.baseline - metric(13);
    let height = metric(17);
    let mut previous: Option<&PlanCardSegment> = None;
    for segment in &line.segments {
        // The space between two runs is selected when the sweep runs on
        // from one into the next.
        if let Some(before) = previous {
            if range.start <= before.end() && range.end >= segment.start {
                let left = before.x + before.drawn_width(font);
                if segment.x > left {
                    fill_selection(canvas, left, top, segment.x - left, height);
                }
            }
        }
        previous = Some(segment);
        let start = range.start.max(segment.start);
        let end = range.end.min(segment.end());
        if start >= end {
            continue;
        }
        let left = segment.x_of(font, start - segment.start);
        let right = segment.x_of(font, end - segment.start);
        fill_selection(canvas, left, top, (right - left).max(1), height);
    }
}

pub(crate) fn render_plan_card(
    canvas: &mut Canvas<'_>,
    font: &Font,
    sidebar: i32,
    width: i32,
    top: i32,
    card: &PlanCard,
    chrome: PlanCardChrome,
) {
    let theme = mutator_theme();
    let palette = theme.palette();
    let typography = &theme.typography().plan;
    let heading_size = theme.text(typography.heading);
    let text_size = theme.text(typography.text);
    let small_size = theme.text(typography.detail);
    let text_color = theme.color(palette.plan.text);
    let faint_color = theme.color(palette.plan.faint);
    let heading_color = theme.color(palette.plan.heading);
    let done_color = theme.color(palette.plan.done);
    let area = card.area(sidebar, width, top);
    skins::on(canvas).card(
        area,
        &looks::plan::card(theme.color(palette.plan.card)),
        State::REST,
    );
    let header = card.header(sidebar, width, top);
    skins::on(canvas).button(
        header,
        &looks::plan::header(),
        State::REST.hovered(chrome.header_hovered),
    );
    let middle = header.y + header.height / 2;
    let baseline = middle + metric(4);
    draw_chevron(
        canvas,
        header.x + 14,
        middle,
        !card.folded,
        heading_color,
        header.y,
        header.y + header.height,
    );
    let right = header.x + header.width - 12;
    let count = format!("{}/{}", card.summary.done, card.summary.total);
    draw_text_right_aligned(
        canvas,
        font,
        right,
        baseline,
        &count,
        heading_size,
        text_color,
    );
    let count_width = text_width(font, &count, heading_size).ceil() as i32;
    let bar_width = metric(96).min(header.width / 4);
    let bar_x = right - count_width - 10 - bar_width;
    progress_bar(
        canvas,
        &theme,
        bar_x,
        middle - 2,
        bar_width,
        card.summary.done,
        card.summary.total,
    );
    let text_x = header.x + 28;
    let label = panel_text("p0631");
    draw_text(
        canvas,
        font,
        text_x,
        baseline,
        label,
        heading_size,
        heading_color,
    );
    let after_label = text_x + text_width(font, label, heading_size).ceil() as i32 + 10;
    // Unfolded, the header says what the plan is for; folded, it says where
    // the chat stands, which is all a folded card is still there to tell.
    let words = if card.folded {
        match &card.summary.current {
            Some(current) if current.doing => panel_format(
                "p0632",
                &[("value0", &current.id), ("value1", &current.title)],
            ),
            Some(current) => panel_format(
                "p0633",
                &[("value0", &current.id), ("value1", &current.title)],
            ),
            None if card.summary.total > 0 && card.summary.done == card.summary.total => {
                panel_text("p0634").to_owned()
            }
            None => card.title.clone(),
        }
    } else if card.title == "Plan" {
        panel_format("p0635", &[("value0", &card.updated)])
    } else {
        panel_format(
            "p0636",
            &[("value0", &card.title), ("value1", &card.updated)],
        )
    };
    draw_fitted_text(
        canvas,
        font,
        after_label,
        baseline,
        &words,
        bar_x - 12 - after_label,
        text_size,
        text_color,
    );
    if card.folded {
        return;
    }
    let lines = plan_card_lines(font, card, sidebar, width, top);
    let right = area.x + area.width - 12;
    for (index, line) in lines.iter().enumerate() {
        let row = card.rows.get(index);
        // Every row but the Finish line does something when pressed, and is
        // lit under the pointer to say so.
        if row.is_some() && chrome.hovered_row == Some(index) {
            skins::on(canvas).button(line.area, &looks::plan::header(), State::REST.hovered(true));
        }
        if let Some(selection) = chrome.selection {
            draw_plan_card_selection(canvas, font, line, index, selection);
        }
        let middle = line.area.y + line.area.height / 2;
        match row {
            Some(PlanCardRow::Section {
                done,
                total,
                folded,
                ..
            }) => {
                let finished = *total > 0 && done == total;
                draw_chevron(
                    canvas,
                    area.x + 6,
                    middle,
                    !folded,
                    faint_color,
                    line.area.y,
                    line.area.y + line.area.height,
                );
                if finished {
                    draw_text(
                        canvas,
                        font,
                        area.x + 16,
                        line.baseline,
                        "✓",
                        small_size,
                        done_color,
                    );
                }
                let counts_width = line
                    .segments
                    .last()
                    .map_or(0, |counts| counts.drawn_width(font));
                progress_bar(
                    canvas,
                    &theme,
                    right - counts_width - 8 - metric(40),
                    middle - 2,
                    metric(40),
                    *done,
                    *total,
                );
            }
            Some(PlanCardRow::Item {
                status,
                needs,
                changed,
                ..
            }) => {
                if *changed {
                    draw_text(
                        canvas,
                        font,
                        area.x + 18,
                        line.baseline,
                        "•",
                        text_size,
                        theme.color(palette.status.running),
                    );
                }
                let (glyph, mut glyph_color) = status_glyph(&theme, *status);
                if *status == Status::Todo && !needs.is_empty() {
                    glyph_color = faint_color;
                }
                draw_text(
                    canvas,
                    font,
                    area.x + 30,
                    line.baseline,
                    glyph,
                    text_size,
                    glyph_color,
                );
            }
            Some(PlanCardRow::More { .. }) => {}
            None => {
                for (step, segment) in card.finish.iter().zip(line.segments.iter().skip(1)) {
                    let (glyph, color) = step_glyph(&theme, step.state);
                    draw_text(
                        canvas,
                        font,
                        segment.x - 14,
                        line.baseline,
                        glyph,
                        small_size,
                        color,
                    );
                }
            }
        }
        for segment in &line.segments {
            draw_text(
                canvas,
                font,
                segment.x,
                line.baseline,
                &segment.drawn,
                segment.size,
                segment.color,
            );
            if segment.struck {
                fill_rect(
                    canvas,
                    segment.x,
                    line.baseline - metric(4),
                    segment.drawn_width(font),
                    1,
                    faint_color,
                );
            }
        }
        if chrome.link_hovered && chrome.hovered_row == Some(index) {
            if let (Some(link), Some(name)) = (line.link, line.segments.last()) {
                fill_rect(
                    canvas,
                    link.x,
                    line.baseline + metric(2),
                    name.drawn_width(font),
                    1,
                    name.color,
                );
            }
        }
    }
}

pub(crate) fn chat_child_view(entry: &ChatEntry, plan: Option<PlanSummary>) -> ChildView {
    // The same reading `plan_read` makes of the store, from the records this
    // window holds of the chat.
    ChildView::of(
        entry.chat.child.as_ref(),
        entry.chat.child_report.as_ref(),
        entry.chat.archived,
        entry.chat.merged.is_some(),
        plan,
    )
}

pub(crate) fn chat_plan_summary<'a>(
    find: &dyn Fn(&str) -> Option<&'a ChatEntry>,
    entry: &'a ChatEntry,
) -> Option<PlanSummary> {
    let plan = entry
        .chat
        .plan
        .as_ref()
        .filter(|plan| !plan.sections.is_empty())?;
    let bound = plan_bound_chats(find, plan, 1);
    Some(plan.summary(&|child| bound.get(child).map(|child| chat_child_view(child, None))))
}

/// Every chat an item of `plan` is bound to, in the plan's order, with
/// repeats.
pub(crate) fn plan_bound_identities(plan: &Plan) -> impl Iterator<Item = &str> {
    plan.items().filter_map(|(_, item)| item.child.as_deref())
}

/// Find a chat of `chats` by walking them, the first listed under an
/// identity answering for it: for a reading that has no identity index.
/// Every lookup walks the list, so the window passes its index instead.
pub(crate) fn chat_in<'a>(chats: &'a [ChatEntry]) -> impl Fn(&str) -> Option<&'a ChatEntry> {
    move |identity| chats.iter().find(|entry| entry.identity() == identity)
}

/// Collects bound chats of `plan` (and `depth` nested levels, level by level) with each identity
/// looked up once.
/// Avoids repeated lookups since coordinator cards and rows rebuild every frame across thousands of
/// chats.
pub(crate) fn plan_bound_chats<'a>(
    find: &dyn Fn(&str) -> Option<&'a ChatEntry>,
    plan: &'a Plan,
    depth: usize,
) -> HashMap<&'a str, &'a ChatEntry> {
    let mut found = HashMap::new();
    let mut wanted = plan_bound_identities(plan).collect::<Vec<_>>();
    for level in 1..=depth {
        let mut next = Vec::new();
        for identity in wanted {
            if found.contains_key(identity) {
                continue;
            }
            let Some(entry) = find(identity) else {
                continue;
            };
            found.insert(entry.identity(), entry);
            if level < depth {
                if let Some(plan) = &entry.chat.plan {
                    next.extend(plan_bound_identities(plan));
                }
            }
        }
        if next.is_empty() {
            break;
        }
        wanted = next;
    }
    found
}

pub(crate) fn plan_progress_share(summary: &PlanSummary) -> f32 {
    if summary.total == 0 {
        0.0
    } else {
        summary.done.min(summary.total) as f32 / summary.total as f32
    }
}

const CHAT_ROW_PLAN_BAR_HEIGHT: i32 = 2;
/// How far above the row's foot its plan bar stands, under the glyphs of its
/// second line.
const CHAT_ROW_PLAN_BAR_LIFT: i32 = 4;

pub(crate) fn render_chat_row_plan_bar(
    canvas: &mut Canvas<'_>,
    left: i32,
    right: i32,
    row_bottom: i32,
    summary: &PlanSummary,
) {
    let width = right - left;
    if width <= 0 || summary.total == 0 {
        return;
    }
    let theme = mutator_theme();
    let palette = theme.palette();
    let y = row_bottom - CHAT_ROW_PLAN_BAR_LIFT - CHAT_ROW_PLAN_BAR_HEIGHT;
    fill_rect(
        canvas,
        left,
        y,
        width,
        CHAT_ROW_PLAN_BAR_HEIGHT,
        theme.color(palette.plan.track),
    );
    let filled = (width as f32 * plan_progress_share(summary)).round() as i32;
    if filled > 0 {
        let color = if summary.done >= summary.total {
            theme.color(palette.status.landed)
        } else {
            theme.color(palette.plan.done)
        };
        fill_rect(canvas, left, y, filled, CHAT_ROW_PLAN_BAR_HEIGHT, color);
    }
}

/// A UI projection of the typed progress; plan instructions remain opaque.
pub(crate) fn plan_summary_label(summary: &PlanSummary) -> String {
    let arguments = [
        ("done", summary.done.to_string()),
        ("total", summary.total.to_string()),
    ];
    let mut line = match &summary.current {
        Some(current) => panel_format(
            if current.doing {
                "plan.summary.now"
            } else {
                "plan.summary.next"
            },
            &[
                ("done", &arguments[0].1),
                ("total", &arguments[1].1),
                ("id", &current.id),
                ("title", &current.title),
            ],
        ),
        None => panel_format(
            if summary.total > 0 && summary.done == summary.total {
                "plan.summary.done"
            } else {
                "plan.summary.count"
            },
            &[("done", &arguments[0].1), ("total", &arguments[1].1)],
        ),
    };
    if summary.blocked > 0 {
        line.push_str(&panel_format(
            "plan.summary.blocked",
            &[("count", &summary.blocked.to_string())],
        ));
    }
    line
}

/// Present the local typed finish facts, while the tool/export projection
/// retains its existing wording and states.
pub(crate) fn plan_finish_display_steps(
    facts: &crate::plan::finish::FinishFacts,
) -> Vec<FinishStep> {
    use crate::plan::finish::{
        self, EarlierFact, FinishFacts, FlakeFact, GateFact, OfferFact, ReportFact,
    };
    let mut steps = finish::steps(facts);
    if matches!(
        facts,
        FinishFacts::Child {
            report: ReportFact::Reviewed,
            ..
        }
    ) {
        // A findings-only review has one completion step, regardless of gates.
        steps[0].label = panel_text("review_completed");
        return steps;
    }
    let (flake, gate) = match facts {
        FinishFacts::Root {
            flake_gate,
            gate,
            offer,
            ..
        } => (*flake_gate, Some(finish::root_gate_shown(*gate, offer))),
        FinishFacts::Child {
            gate_mode,
            flake_gate,
            gate,
            ..
        } => {
            if *gate_mode == crate::ChildGateMode::NoGates {
                (None, None)
            } else {
                (*flake_gate, Some(*gate))
            }
        }
    };
    let mut at = 0;
    if let Some(flake) = flake {
        steps[at].note = match flake {
            FlakeFact::Owed { remaining } => crate::ui::view::panels_localization::count(
                "plan.finish.tests_owed",
                remaining as u64,
            ),
            FlakeFact::Running => panel_text("plan.finish.repeating").to_owned(),
            FlakeFact::Satisfied => panel_text("plan.finish.no_runs").to_owned(),
        };
        at += 1;
    }
    if let Some(gate) = gate {
        steps[at].note = match gate {
            GateFact::NotYet => String::new(),
            GateFact::Running { finished: None } => panel_text("p0200").to_owned(),
            GateFact::Running {
                finished: Some((done, total)),
            } => panel_format(
                "plan.finish.jobs",
                &[("done", &done.to_string()), ("total", &total.to_string())],
            ),
            GateFact::Accepted => panel_text("plan.finish.accepted").to_owned(),
        };
        if matches!(
            facts,
            FinishFacts::Child {
                gate_mode: crate::ChildGateMode::ChildDecides,
                ..
            }
        ) && steps[at].state == StepState::Waiting
        {
            steps[at].note = panel_text("plan.finish.child_decides").to_owned();
        }
        at += 1;
    }
    match facts {
        FinishFacts::Root { offer, earlier, .. } => {
            steps[at].label = panel_text("plan.finish.press");
            steps[at].note = match offer {
                OfferFact::Offered { press } => {
                    panel_format("plan.finish.wait_press", &[("press", press)])
                }
                OfferFact::WithManager => panel_text("plan.finish.with_manager").to_owned(),
                _ => String::new(),
            };
            steps[at + 1].label = panel_text("plan.finish.landed");
            steps[at + 1].note = match (offer, earlier) {
                (OfferFact::Landed { commit }, _) => panel_format(
                    "plan.finish.as_commit",
                    &[("commit", commit.get(..12).unwrap_or(commit))],
                ),
                (_, Some(EarlierFact::WithManager)) => {
                    panel_text("plan.finish.earlier_with_manager").to_owned()
                }
                (_, Some(EarlierFact::Landed { commit })) => panel_format(
                    "plan.finish.earlier_landed",
                    &[("commit", commit.get(..12).unwrap_or(commit))],
                ),
                (_, None) => String::new(),
            };
        }
        FinishFacts::Child { report, .. } => {
            steps[at].label = panel_text("plan.finish.reported");
            if let ReportFact::Reported {
                commit,
                current: false,
            } = report
            {
                steps[at].note = panel_format(
                    "plan.finish.reported_more",
                    &[("commit", commit.get(..12).unwrap_or(commit))],
                );
            }
            steps[at + 1].label = panel_text("plan.finish.coordinator_merged");
        }
    }
    steps
}
