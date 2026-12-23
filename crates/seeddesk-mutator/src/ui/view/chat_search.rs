//! Ctrl+Shift+F search panel deriving list, order, and daily timeline from crate::chat_search
//! reports.
//! Window-known worktree ID and title matches appear immediately as the query is typed (before
//! transcripts are read). Worktree ID matches sort first; title matches take the order in force.

use super::*;
use crate::chat_search::{ChatSearchHit, ChatSearchSnippet, StripBin, CHAT_SEARCH_STRIP_BINS};
use crate::{
    draw_text_clipped, find_folded, folded, ChatMessage, Speaker, MAX_TRANSCRIPT_FIND_BYTES,
};
use seeddesk_ui::appearance::metric;
use std::collections::{HashMap, HashSet};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ChatSearchScope {
    #[default]
    Every,
    Working,
    Archived,
}

impl ChatSearchScope {
    pub(crate) const ALL: [Self; 3] = [Self::Every, Self::Working, Self::Archived];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Every => text("All"),
            Self::Working => text("Working"),
            Self::Archived => text("Archived"),
        }
    }

    pub(crate) const fn admits(self, archived: bool) -> bool {
        match self {
            Self::Every => true,
            Self::Working => !archived,
            Self::Archived => archived,
        }
    }

    pub(crate) fn stepped(self, forward: bool) -> Self {
        let index = Self::ALL
            .iter()
            .position(|scope| *scope == self)
            .unwrap_or(0);
        let count = Self::ALL.len();
        Self::ALL[if forward {
            (index + 1) % count
        } else {
            (index + count - 1) % count
        }]
    }
}

/// The order the found chats are listed in. The control names the order in
/// force, and pressing it takes the other.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ChatSearchOrder {
    #[default]
    Newest,
    MostMatches,
}

impl ChatSearchOrder {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Newest => text("Newest first"),
            Self::MostMatches => text("Most matches first"),
        }
    }

    pub(crate) const fn next(self) -> Self {
        match self {
            Self::Newest => Self::MostMatches,
            Self::MostMatches => Self::Newest,
        }
    }
}

/// A stretch of local calendar days, counted from 1970-01-01, which a press
/// on the timeline narrows the results to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChatSearchPeriod {
    pub(crate) first_day: i32,
    pub(crate) days: i32,
}

impl ChatSearchPeriod {
    pub(crate) fn contains(self, day: i32) -> bool {
        day >= self.first_day && day < self.first_day.saturating_add(self.days)
    }

    pub(crate) fn window(self) -> Option<std::ops::Range<u64>> {
        Some(local_day_start_ms(self.first_day)?..local_day_start_ms(self.first_day + self.days)?)
    }

    pub(crate) fn label(self) -> String {
        let preferences = seeddesk_locale::presentation::preferences();
        let label = |day_number| {
            let (year, month, day) = civil_from_days(day_number);
            if preferences.language == seeddesk_locale::Language::English
                && preferences.region.is_none()
            {
                format!("{day:02}.{month:02}.{:02}", year.rem_euclid(100))
            } else {
                preferences.display_date(seeddesk_locale::Civil {
                    year,
                    month: month as u8,
                    day: day as u8,
                    ..seeddesk_locale::Civil::EXAMPLE
                })
            }
        };
        if self.days <= 1 {
            return label(self.first_day);
        }
        if preferences.language == seeddesk_locale::Language::English
            && preferences.region.is_none()
        {
            let (_, month, day) = civil_from_days(self.first_day);
            let (last_year, last_month, last_day) = civil_from_days(self.first_day + self.days - 1);
            return format!(
                "{day:02}.{month:02}.–{last_day:02}.{last_month:02}.{:02}",
                last_year.rem_euclid(100)
            );
        }
        format!(
            "{}–{}",
            label(self.first_day),
            label(self.first_day + self.days - 1)
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChatSearchAction {
    Field,
    Scope(ChatSearchScope),
    Order,
    /// A bar of the timeline: narrow the results to the days it stands for,
    /// or show every day again when they already are.
    Period(ChatSearchPeriod),
    AllDays,
    /// A result's heading, by its place in the list: what its first row does.
    Chat(usize),
    /// One row of a result: open the chat at the message it quotes, or as it
    /// was left for the row naming its worktree ID.
    Snippet(usize, usize),
    Strip(usize, usize),
}

impl ChatSearchAction {
    pub(crate) fn label(self) -> String {
        match self {
            Self::Field => text("Search all chats").to_owned(),
            Self::Scope(scope) => scope.label().to_owned(),
            Self::Order => text("Order").to_owned(),
            Self::Period(period) => period.label(),
            Self::AllDays => text("Show all days").to_owned(),
            Self::Chat(_) => text("Open chat").to_owned(),
            Self::Snippet(..) => text("Open chat at this match").to_owned(),
            Self::Strip(..) => text("Open chat at these matches").to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ListedChat {
    pub(crate) hit: usize,
    pub(crate) title: String,
    pub(crate) archived: bool,
    /// What the chat's agent is called in its quotes, for an answer that
    /// names no model of its own.
    pub(crate) voice: String,
    /// The chat's worktree ID, when the query is part of it. It stands as
    /// the card's first row, above the quotes.
    pub(crate) worktree: Option<WorktreeIdMatch>,
    /// Where the title holds the query, which the card's heading lights.
    pub(crate) titled: Option<std::ops::Range<usize>>,
}

impl ListedChat {
    pub(crate) fn rows(&self, hit: &ChatSearchHit) -> usize {
        usize::from(self.worktree.is_some() || self.title_row(hit, 0).is_some())
            + hit.snippets.len()
    }

    /// The row of a chat found by its title alone, so the keyboard and a
    /// press have something to open it by, as every other result has.
    pub(crate) fn title_row(
        &self,
        hit: &ChatSearchHit,
        row: usize,
    ) -> Option<&std::ops::Range<usize>> {
        self.titled
            .as_ref()
            .filter(|_| row == 0 && self.worktree.is_none() && hit.snippets.is_empty())
    }

    /// How many matches the card stands for. A title counts only where the
    /// chat says nothing of the query: it is usually its first message, whose
    /// matches are counted already.
    fn matches(&self, hit: &ChatSearchHit) -> usize {
        hit.matches.max(usize::from(self.titled.is_some()))
    }

    pub(crate) fn worktree_row(&self, row: usize) -> Option<&WorktreeIdMatch> {
        self.worktree.as_ref().filter(|_| row == 0)
    }

    pub(crate) fn quote_row<'hit>(
        &self,
        hit: &'hit ChatSearchHit,
        row: usize,
    ) -> Option<&'hit ChatSearchSnippet> {
        hit.snippets
            .get(row.checked_sub(usize::from(self.worktree.is_some()))?)
    }
}

/// How closely a query names a worktree ID, the closest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum WorktreeIdCloseness {
    /// The whole ID, or whole parts of it, such as the chat's number.
    Whole,
    Beginning,
    Inside,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorktreeIdMatch {
    pub(crate) id: String,
    pub(crate) mark: std::ops::Range<usize>,
    pub(crate) closeness: WorktreeIdCloseness,
}

const WORKTREE_ID_PREFIX: &str = "chat-";

/// Where `id` holds `query`, in the place it names the ID most closely.
/// A query of nothing but the prefix every ID shares names no chat.
pub(crate) fn worktree_id_match(id: &str, query: &str) -> Option<WorktreeIdMatch> {
    let query = query.trim().to_ascii_lowercase();
    if query.is_empty() || query.len() > id.len() {
        return None;
    }
    let shared = if id.starts_with(WORKTREE_ID_PREFIX) {
        WORKTREE_ID_PREFIX.len()
    } else {
        0
    };
    let (closeness, start) = id
        .match_indices(&query)
        .filter_map(|(start, _)| {
            let end = start + query.len();
            if !id
                .get(start.max(shared)..end)?
                .contains(|character: char| character.is_ascii_alphanumeric())
            {
                return None;
            }
            let begins = start == 0 || id.as_bytes()[start - 1] == b'-';
            let ends = end == id.len() || id.as_bytes()[end] == b'-';
            let closeness = match (begins, ends) {
                (true, true) => WorktreeIdCloseness::Whole,
                (true, false) => WorktreeIdCloseness::Beginning,
                (false, _) => WorktreeIdCloseness::Inside,
            };
            Some((closeness, start))
        })
        .min()?;
    Some(WorktreeIdMatch {
        id: id.to_owned(),
        mark: start..start + query.len(),
        closeness,
    })
}

/// Where `title` first holds `query`, whatever the case of either and, as in a conversation,
/// with the query's own spaces.
pub(crate) fn title_match(title: &str, query: &str) -> Option<std::ops::Range<usize>> {
    if query.trim().is_empty() {
        return None;
    }
    let query = query.chars().map(folded).collect::<Vec<_>>();
    find_folded(title, 0, &query)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TimelineDay {
    pub(crate) working: u32,
    pub(crate) archived: u32,
    pub(crate) chats: u32,
}

impl TimelineDay {
    fn matches(self) -> u32 {
        self.working.saturating_add(self.archived)
    }

    fn add(&mut self, other: Self) {
        self.working = self.working.saturating_add(other.working);
        self.archived = self.archived.saturating_add(other.archived);
        self.chats = self.chats.saturating_add(other.chats);
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChatSearchTimeline {
    pub(crate) first_day: i32,
    /// One entry per day from `first_day` on; empty while nothing was found.
    pub(crate) days: Vec<TimelineDay>,
}

/// The least the timeline spans, so a word said on one day stands as one
/// bar among a month of days rather than filling the whole strip.
const TIMELINE_LEAST_DAYS: i32 = 30;

#[cfg(test)]
pub(crate) const CHAT_SEARCH_STOPPED: &str =
    "The search stopped unexpectedly. Close this panel with Escape and press Ctrl+Shift+F to search again.";

pub(crate) fn chat_search_stopped_notice() -> crate::frontend::notice::Notice {
    crate::frontend::notice::Notice::navigation_text("search.stopped")
}

/// Where the reader stands in the results: a chat, by identity so the place
/// survives the list growing under it, and one of its card's rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChatSearchPlace {
    pub(crate) identity: String,
    pub(crate) snippet: usize,
}

#[derive(Default)]
pub(crate) struct ChatSearchPanel {
    pub(crate) paste_session: uuid::Uuid,
    pub(crate) query: Editor,
    pub(crate) scope: ChatSearchScope,
    pub(crate) order: ChatSearchOrder,
    pub(crate) period: Option<ChatSearchPeriod>,
    pub(crate) generation: u64,
    pub(crate) asked_query: String,
    /// The search the results below answer, and the query they answer. The
    /// results of an older search stay on screen until the newer one reports
    /// its first chats, so typing does not blank the list between letters.
    pub(crate) answered: u64,
    pub(crate) answered_query: String,
    /// Every chat the answered search found the query in, at any time, and
    /// an empty entry without messages for each chat listed for its worktree
    /// ID or its title alone.
    pub(crate) hits: Vec<ChatSearchHit>,
    pub(crate) searched: usize,
    pub(crate) total: usize,
    pub(crate) finished: bool,
    pub(crate) unreadable: usize,
    pub(crate) left_out: usize,
    pub(crate) stopped: Option<crate::frontend::notice::Notice>,
    pub(crate) listed: Vec<ListedChat>,
    pub(crate) timeline: ChatSearchTimeline,
    pub(crate) scroll: i32,
    pub(crate) highlighted: Option<ChatSearchPlace>,
    /// The local day each hour of the results fell on, which every
    /// relisting would otherwise ask the time zone for again.
    days_of_hours: HashMap<u32, i32>,
}

impl ChatSearchPanel {
    pub(crate) fn new(seed: &str, scope: ChatSearchScope, order: ChatSearchOrder) -> Self {
        let mut panel = Self {
            paste_session: uuid::Uuid::new_v4(),
            scope,
            order,
            ..Self::default()
        };
        if !seed.is_empty()
            && seed.len() <= MAX_TRANSCRIPT_FIND_BYTES
            && panel.query.try_insert_str(seed).is_ok()
        {
            panel.query.select_all();
        }
        panel
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        self.query
            .retained_text_bytes()
            .saturating_add(self.asked_query.capacity())
            .saturating_add(self.answered_query.capacity())
            .saturating_add(
                self.hits
                    .iter()
                    .map(|hit| std::mem::size_of::<ChatSearchHit>() + hit.retained_bytes())
                    .sum::<usize>(),
            )
            .saturating_add(
                self.listed
                    .iter()
                    .map(|listed| {
                        std::mem::size_of::<ListedChat>()
                            + listed.title.capacity()
                            + listed.voice.capacity()
                            + listed
                                .worktree
                                .as_ref()
                                .map_or(0, |worktree| worktree.id.capacity())
                    })
                    .sum::<usize>(),
            )
            .saturating_add(self.timeline.days.capacity() * std::mem::size_of::<TimelineDay>())
            .saturating_add(self.days_of_hours.capacity() * 8)
    }

    pub(crate) fn result(&self, listed: usize) -> Option<(&ListedChat, &ChatSearchHit)> {
        let entry = self.listed.get(listed)?;
        Some((entry, self.hits.get(entry.hit)?))
    }

    pub(crate) fn highlighted_place(&self) -> Option<(usize, usize)> {
        let place = self.highlighted.as_ref()?;
        let listed = self
            .listed
            .iter()
            .position(|entry| self.hits[entry.hit].identity == place.identity)?;
        Some((listed, place.snippet))
    }

    /// Take a report for the search last asked. A report for an older search
    /// is dropped: the reader has typed past it.
    pub(crate) fn adopt(&mut self, event: crate::chat_search::ChatSearchEvent) -> bool {
        use crate::chat_search::ChatSearchEvent;
        match event {
            ChatSearchEvent::Found {
                generation,
                searched,
                total,
                hits,
            } => {
                if generation != self.generation {
                    return false;
                }
                if self.answered != generation {
                    self.answered = generation;
                    self.answered_query.clone_from(&self.asked_query);
                    self.hits.clear();
                    self.finished = false;
                    self.unreadable = 0;
                    self.left_out = 0;
                    self.scroll = 0;
                    self.highlighted = None;
                }
                self.hits.extend(hits);
                self.searched = searched;
                self.total = total;
                true
            }
            ChatSearchEvent::Finished {
                generation,
                total,
                unreadable,
                left_out,
            } => {
                if generation != self.generation || self.answered != generation {
                    return false;
                }
                self.finished = true;
                self.searched = total;
                self.total = total;
                self.unreadable = unreadable;
                self.left_out = left_out;
                true
            }
            ChatSearchEvent::Stopped { .. } => {
                self.stopped = Some(chat_search_stopped_notice());
                true
            }
        }
    }

    /// Derive the list and the timeline from the results, the scope and the
    /// order, reading each found chat's title and archive state from
    /// `chats` as the chat list holds them now.
    pub(crate) fn relist(&mut self, chats: &[ChatEntry], today: Option<i32>) {
        let places = chats
            .iter()
            .enumerate()
            .map(|(index, entry)| (entry.identity(), index))
            .collect::<HashMap<_, _>>();
        let mut worktrees = HashMap::new();
        let mut titles = HashMap::new();
        for (index, entry) in chats.iter().enumerate() {
            if entry.is_searchable() && !self.query.text().is_empty() {
                if let Some(found) = worktree_id_match(entry.worktree_id(), self.query.text()) {
                    worktrees.insert(index, found);
                }
                if let Some(found) = title_match(&entry.chat.title(), self.query.text()) {
                    titles.insert(index, found);
                }
            }
        }
        self.hits.retain(|hit| hit.messages > 0);
        let said = self
            .hits
            .iter()
            .filter_map(|hit| places.get(hit.identity.as_str()).copied())
            .collect::<HashSet<_>>();
        let mut unsaid = worktrees
            .keys()
            .chain(titles.keys())
            .copied()
            .filter(|place| !said.contains(place))
            .collect::<Vec<_>>();
        unsaid.sort_unstable();
        unsaid.dedup();
        self.hits
            .extend(unsaid.into_iter().map(|place| ChatSearchHit {
                identity: chats[place].identity().to_owned(),
                messages: 0,
                matches: 0,
                matched_messages: 0,
                latest_unix_ms: chats[place].shared.created_unix_ms,
                strip: Vec::new(),
                snippets: Vec::new(),
                hours: Vec::new(),
            }));
        let mut listed = Vec::new();
        let mut days = HashMap::<i32, TimelineDay>::new();
        for (index, hit) in self.hits.iter().enumerate() {
            let Some(place) = places.get(hit.identity.as_str()).copied() else {
                continue;
            };
            let entry = &chats[place];
            if entry.chat.deleting {
                continue;
            }
            let archived = entry.chat.archived;
            if !self.scope.admits(archived) {
                continue;
            }
            let mut said = HashMap::<i32, u32>::new();
            for (hour, count) in &hit.hours {
                let day = *self
                    .days_of_hours
                    .entry(*hour)
                    .or_insert_with(|| local_day_of_hour(*hour).unwrap_or_default());
                let slot = said.entry(day).or_default();
                *slot = slot.saturating_add(*count);
            }
            for (day, count) in said {
                let slot = days.entry(day).or_default();
                slot.add(if archived {
                    TimelineDay {
                        working: 0,
                        archived: count,
                        chats: 1,
                    }
                } else {
                    TimelineDay {
                        working: count,
                        archived: 0,
                        chats: 1,
                    }
                });
            }
            let worktree = worktrees.remove(&place);
            let titled = titles.remove(&place);
            // A title was said on no day, so it is no answer to a list
            // narrowed to some.
            let named = worktree.is_some() || (titled.is_some() && self.period.is_none());
            if hit.matches == 0 && !named {
                continue;
            }
            listed.push(ListedChat {
                hit: index,
                worktree,
                titled,
                title: entry.chat.title(),
                archived,
                voice: entry.chat.message_voice_label(&ChatMessage {
                    speaker: Speaker::Agent,
                    text: String::new(),
                    item_id: None,
                    model: None,
                    at_unix_ms: None,
                }),
            });
        }
        let hits = &self.hits;
        let named = |entry: &ListedChat| {
            entry
                .worktree
                .as_ref()
                .map_or((true, None), |worktree| (false, Some(worktree.closeness)))
        };
        listed.sort_by(|left, right| {
            let (left_hit, right_hit) = (&hits[left.hit], &hits[right.hit]);
            let newest = right_hit.latest_unix_ms.cmp(&left_hit.latest_unix_ms);
            let most = right.matches(right_hit).cmp(&left.matches(left_hit));
            named(left)
                .cmp(&named(right))
                .then(match self.order {
                    ChatSearchOrder::Newest => newest.then(most),
                    ChatSearchOrder::MostMatches => most.then(newest),
                })
                .then_with(|| left_hit.identity.cmp(&right_hit.identity))
        });
        self.listed = listed;
        self.timeline = timeline_of(&days, today);
        let highlighted_stands = self.highlighted_place().is_some_and(|(listed, row)| {
            self.result(listed)
                .is_some_and(|(entry, hit)| row < entry.rows(hit))
        });
        if !highlighted_stands {
            self.highlight_first();
        }
    }

    pub(crate) fn highlight_first(&mut self) {
        self.highlighted = self.listed.first().map(|entry| ChatSearchPlace {
            identity: self.hits[entry.hit].identity.clone(),
            snippet: 0,
        });
    }

    pub(crate) fn lists_worktree(&self) -> bool {
        self.listed
            .first()
            .is_some_and(|entry| entry.worktree.is_some())
    }

    fn places(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.listed.iter().enumerate().flat_map(|(listed, entry)| {
            (0..entry.rows(&self.hits[entry.hit])).map(move |row| (listed, row))
        })
    }

    pub(crate) fn step_highlight(&mut self, by: i32) -> Option<(usize, usize)> {
        let places = self.places().collect::<Vec<_>>();
        let last = places.len().checked_sub(1)?;
        let current = self
            .highlighted_place()
            .and_then(|place| places.iter().position(|candidate| *candidate == place));
        let next = match current {
            None => 0,
            Some(current) => usize::try_from(
                i64::try_from(current)
                    .unwrap_or(i64::MAX)
                    .saturating_add(i64::from(by))
                    .clamp(0, i64::try_from(last).unwrap_or(i64::MAX)),
            )
            .unwrap_or(0),
        };
        let (listed, snippet) = places[next];
        self.highlighted = Some(ChatSearchPlace {
            identity: self.hits[self.listed[listed].hit].identity.clone(),
            snippet,
        });
        Some((listed, snippet))
    }

    /// How many matches, in how many chats, the list shows, and how many of
    /// those chats are archived. A worktree ID holding the query is a match,
    /// and so is the title of a chat that does not say it.
    pub(crate) fn totals(&self) -> (usize, usize, usize) {
        let matches = self
            .listed
            .iter()
            .map(|entry| {
                let hit = &self.hits[entry.hit];
                if entry.worktree.is_some() {
                    hit.matches + 1
                } else {
                    entry.matches(hit)
                }
            })
            .sum();
        let archived = self.listed.iter().filter(|entry| entry.archived).count();
        (matches, self.listed.len(), archived)
    }
}

fn timeline_of(days: &HashMap<i32, TimelineDay>, today: Option<i32>) -> ChatSearchTimeline {
    let Some(first) = days.keys().copied().min() else {
        return ChatSearchTimeline::default();
    };
    let last = days
        .keys()
        .copied()
        .max()
        .unwrap_or(first)
        .max(today.unwrap_or(first));
    let first = first.min(last - (TIMELINE_LEAST_DAYS - 1));
    let span = usize::try_from(last - first + 1).unwrap_or(1).min(36_600);
    let mut timeline = ChatSearchTimeline {
        first_day: first,
        days: vec![TimelineDay::default(); span],
    };
    for (day, counted) in days {
        if let Some(slot) = usize::try_from(day - first)
            .ok()
            .and_then(|index| timeline.days.get_mut(index))
        {
            *slot = *counted;
        }
    }
    timeline
}

pub(crate) fn day_number(year: i32, month: u32, day: u32) -> i32 {
    i32::try_from(crate::days_from_civil(i64::from(year), month, day)).unwrap_or(i32::MAX)
}

fn civil_from_days(days: i32) -> (i32, u32, u32) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i32::from(month <= 2);
    (
        year,
        u32::try_from(month).unwrap_or(1),
        u32::try_from(day).unwrap_or(1),
    )
}

pub(crate) fn local_day_of_ms(unix_ms: u64) -> Option<i32> {
    let tm = seeddesk_core::clock::local_time(libc::time_t::try_from(unix_ms / 1000).ok()?)?;
    Some(day_number(
        tm.tm_year.checked_add(1900)?,
        u32::try_from(tm.tm_mon.checked_add(1)?).ok()?,
        u32::try_from(tm.tm_mday).ok()?,
    ))
}

fn local_day_of_hour(hour: u32) -> Option<i32> {
    local_day_of_ms(u64::from(hour).saturating_mul(3_600_000))
}

pub(crate) fn local_day_start_ms(day: i32) -> Option<u64> {
    let (year, month, date) = civil_from_days(day);
    // SAFETY: `tm` is plain data; every field the conversion reads is set
    // below and the rest are meant to be zero.
    let mut tm = unsafe { std::mem::zeroed::<libc::tm>() };
    tm.tm_year = year - 1900;
    tm.tm_mon = i32::try_from(month).ok()? - 1;
    tm.tm_mday = i32::try_from(date).ok()?;
    tm.tm_isdst = -1;
    let seconds = seeddesk_core::clock::local_time_to_epoch(&tm)?;
    u64::try_from(seconds).ok()?.checked_mul(1000)
}

const MONTH_NAMES: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

#[cfg(test)]
fn card_gap() -> i32 {
    crate::themed_metric(|spacing| spacing.search.card_gap)
}

fn card_height_with(theme: &crate::MutatorTheme, rows: usize) -> i32 {
    let spacing = &theme.spacing().search;
    theme.metric(spacing.card_padding) * 2
        + theme.metric(spacing.heading_height)
        + theme.metric(spacing.strip_height)
        + theme.metric(spacing.quote_height) * i32::try_from(rows).unwrap_or(i32::MAX / 64)
}

#[cfg(test)]
pub(crate) fn card_height(rows: usize) -> i32 {
    card_height_with(&mutator_theme(), rows)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChatSearchCard {
    pub(crate) listed: usize,
    pub(crate) area: Area,
    pub(crate) strip: Area,
    /// The stretches of the strip that hold matches, each where it is drawn.
    pub(crate) bins: Vec<(usize, Area)>,
    pub(crate) quotes: Vec<Area>,
}

pub(crate) struct ChatSearchLayout {
    pub(crate) field: Area,
    pub(crate) controls: Vec<(ChatSearchAction, Area, String)>,
    pub(crate) summary_baseline: i32,
    pub(crate) timeline: Area,
    pub(crate) bars: Vec<(ChatSearchPeriod, Area, TimelineDay)>,
    pub(crate) bar_floor: i32,
    pub(crate) bar_room: i32,
    pub(crate) list: Area,
    pub(crate) cards: Vec<ChatSearchCard>,
    pub(crate) max_scroll: i32,
    pub(crate) scrollbar: Scrollbar,
}

impl ChatSearchLayout {
    pub(crate) fn action_at(&self, position: (f64, f64)) -> Option<ChatSearchAction> {
        let (x, y) = position;
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        if self.field.contains(x, y) {
            return Some(ChatSearchAction::Field);
        }
        if let Some((action, _, _)) = self
            .controls
            .iter()
            .find(|(_, area, _)| area.contains(x, y))
        {
            return Some(*action);
        }
        if let Some((period, _, _)) = self.bars.iter().find(|(_, area, _)| area.contains(x, y)) {
            return Some(ChatSearchAction::Period(*period));
        }
        if !self.list.contains(x, y) {
            return None;
        }
        let card = self.cards.iter().find(|card| card.area.contains(x, y))?;
        if let Some((bin, _)) = card.bins.iter().find(|(_, area)| area.contains(x, y)) {
            return Some(ChatSearchAction::Strip(card.listed, *bin));
        }
        if let Some(quote) = card.quotes.iter().position(|area| area.contains(x, y)) {
            return Some(ChatSearchAction::Snippet(card.listed, quote));
        }
        Some(ChatSearchAction::Chat(card.listed))
    }

    /// Where `action` is drawn, while it is, cut to the list for a result:
    /// the part of a card scrolled under the timeline is neither drawn nor
    /// lit.
    pub(crate) fn area_of(&self, action: ChatSearchAction) -> Option<Area> {
        let in_list = |area: Area| {
            let top = area.y.max(self.list.y);
            let bottom = area
                .y
                .saturating_add(area.height)
                .min(self.list.y.saturating_add(self.list.height));
            (bottom > top).then_some(Area {
                y: top,
                height: bottom - top,
                ..area
            })
        };
        match action {
            ChatSearchAction::Field => Some(self.field),
            ChatSearchAction::Period(period) => self
                .bars
                .iter()
                .find(|(candidate, _, _)| *candidate == period)
                .map(|(_, area, _)| *area),
            ChatSearchAction::Chat(listed) => self
                .cards
                .iter()
                .find(|card| card.listed == listed)
                .and_then(|card| in_list(card.area)),
            ChatSearchAction::Snippet(listed, quote) => self
                .cards
                .iter()
                .find(|card| card.listed == listed)
                .and_then(|card| card.quotes.get(quote).copied())
                .and_then(in_list),
            ChatSearchAction::Strip(listed, bin) => self
                .cards
                .iter()
                .find(|card| card.listed == listed)
                .and_then(|card| {
                    card.bins
                        .iter()
                        .find(|(candidate, _)| *candidate == bin)
                        .map(|(_, area)| *area)
                })
                .and_then(in_list),
            ChatSearchAction::Scope(_) | ChatSearchAction::Order | ChatSearchAction::AllDays => {
                self.controls
                    .iter()
                    .find(|(candidate, _, _)| *candidate == action)
                    .map(|(_, area, _)| *area)
            }
        }
    }
}

/// Where the top of result `listed`'s card stands below the top of the
/// whole list, and the top of its card's row `quote` below that.
pub(crate) fn chat_search_offsets(
    panel: &ChatSearchPanel,
    listed: usize,
    quote: usize,
) -> (i32, i32) {
    let theme = mutator_theme();
    let spacing = &theme.spacing().search;
    let gap = theme.metric(spacing.card_gap);
    let top = panel.listed[..listed.min(panel.listed.len())]
        .iter()
        .map(|entry| card_height_with(&theme, entry.rows(&panel.hits[entry.hit])) + gap)
        .sum::<i32>();
    (
        top,
        theme.metric(spacing.card_padding)
            + theme.metric(spacing.heading_height)
            + theme.metric(spacing.strip_height)
            + theme.metric(spacing.quote_height) * i32::try_from(quote).unwrap_or(0),
    )
}

pub(crate) fn chat_search_content_height(panel: &ChatSearchPanel) -> i32 {
    let theme = mutator_theme();
    let gap = theme.metric(theme.spacing().search.card_gap);
    panel
        .listed
        .iter()
        .map(|entry| card_height_with(&theme, entry.rows(&panel.hits[entry.hit])) + gap)
        .sum()
}

struct SearchControlGeometry {
    field: Area,
    scopes: [Area; 3],
    order: Area,
    summary_baseline: i32,
    timeline: Area,
}

fn search_control_geometry(
    theme: &crate::MutatorTheme,
    sidebar: i32,
    width: i32,
    top: i32,
) -> SearchControlGeometry {
    let spacing = &theme.spacing().search;
    let control_height = theme.metric(spacing.control_height);
    let padding = if width - sidebar >= metric(520) {
        metric(22)
    } else {
        metric(8)
    };
    let x = sidebar + padding;
    let room = (width - x - padding).max(1);
    let row = top + metric(12);
    let gap = metric(12);
    let scope_width = metric(84).min(room);
    let order_width = metric(150).min(room);
    let single_row = room >= metric(160) + scope_width * 3 + order_width + gap * 2;
    let field = Area {
        x,
        y: row,
        width: if single_row {
            room - scope_width * 3 - order_width - gap * 2
        } else {
            room
        },
        height: control_height,
    };
    let mut control_x = if single_row {
        field.x + field.width + gap
    } else {
        x
    };
    let mut control_y = if single_row {
        row
    } else {
        row + control_height + gap
    };
    let scopes = std::array::from_fn(|_| {
        if control_x + scope_width > x + room {
            control_x = x;
            control_y += control_height + gap;
        }
        let area = Area {
            x: control_x,
            y: control_y,
            width: scope_width,
            height: control_height,
        };
        control_x += scope_width;
        area
    });
    control_x += gap;
    if control_x + order_width > x + room {
        control_x = x;
        control_y += control_height + gap;
    }
    let order = Area {
        x: control_x,
        y: control_y,
        width: order_width,
        height: control_height,
    };
    let summary_baseline = control_y + control_height + metric(26);
    let timeline = Area {
        x,
        y: summary_baseline + metric(14),
        width: room,
        height: theme.metric(spacing.timeline_height),
    };
    SearchControlGeometry {
        field,
        scopes,
        order,
        summary_baseline,
        timeline,
    }
}

/// The reserved field, filter and timeline bands plus three readable result rows.
pub(crate) fn chat_search_minimum_height(sidebar: i32, width: u32) -> i32 {
    let theme = mutator_theme();
    let geometry = search_control_geometry(&theme, sidebar, width as i32, 0);
    geometry.timeline.y
        + geometry.timeline.height
        + metric(12)
        + 3 * theme.metric(theme.spacing().search.quote_height)
        + metric(12)
}

pub(crate) fn chat_search_layout(
    panel: &ChatSearchPanel,
    sidebar: i32,
    width: u32,
    height: u32,
    top: i32,
) -> ChatSearchLayout {
    let theme = mutator_theme();
    let spacing = &theme.spacing().search;
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let SearchControlGeometry {
        field,
        scopes,
        order,
        summary_baseline,
        timeline,
    } = search_control_geometry(&theme, sidebar, width, top);
    let x = timeline.x;
    let room = timeline.width;
    let mut controls = ChatSearchScope::ALL
        .into_iter()
        .zip(scopes)
        .map(|(scope, area)| {
            (
                ChatSearchAction::Scope(scope),
                area,
                scope.label().to_owned(),
            )
        })
        .collect::<Vec<_>>();
    controls.push((
        ChatSearchAction::Order,
        order,
        panel.order.label().to_owned(),
    ));
    if panel.period.is_some() {
        let width = metric(118).min((timeline.width - metric(12)).max(1));
        controls.push((
            ChatSearchAction::AllDays,
            Area {
                x: timeline.x + timeline.width - width - metric(6),
                y: timeline.y + metric(4),
                width,
                height: metric(22),
            },
            text("Show all days").to_owned(),
        ));
    }
    let bar_floor = timeline.y + timeline.height - metric(24);
    let bar_room = metric(52);
    let mut bars = Vec::new();
    let span = panel.timeline.days.len();
    if span > 0 {
        let inner = (timeline.width - metric(20)).max(1);
        let most_bars = usize::try_from(inner / metric(5)).unwrap_or(1).max(1);
        // Days are gathered into bars of equal length once a bar per day
        // would be narrower than the pointer can tell apart.
        let per_bar = span.div_ceil(most_bars);
        let count = i32::try_from(span.div_ceil(per_bar)).unwrap_or(1);
        let per_bar = i32::try_from(per_bar).unwrap_or(1);
        let span = i32::try_from(span).unwrap_or(i32::MAX);
        for bar in 0..count {
            let first = bar * per_bar;
            let days = per_bar.min(span - first);
            let mut total = TimelineDay::default();
            for day in first..first + days {
                if let Some(counted) = usize::try_from(day)
                    .ok()
                    .and_then(|index| panel.timeline.days.get(index))
                {
                    total.add(*counted);
                }
            }
            let left = timeline.x + metric(10) + inner * bar / count;
            let right = timeline.x + metric(10) + inner * (bar + 1) / count;
            bars.push((
                ChatSearchPeriod {
                    first_day: panel.timeline.first_day + first,
                    days,
                },
                Area {
                    x: left,
                    y: bar_floor - bar_room,
                    width: (right - left).max(1),
                    height: bar_room,
                },
                total,
            ));
        }
    }
    let list_top = timeline.y + timeline.height + metric(12);
    let list = Area {
        x,
        y: list_top,
        width: room,
        height: (height - list_top - metric(12)).max(0),
    };
    let card_width = (room - scrollbar_width() - metric(12)).max(1);
    let content = chat_search_content_height(panel);
    let max_scroll = (content - list.height).max(0);
    let scroll = panel.scroll.clamp(0, max_scroll);
    let card_padding = theme.metric(spacing.card_padding);
    let heading_height = theme.metric(spacing.heading_height);
    let strip_height = theme.metric(spacing.strip_height);
    let quote_height = theme.metric(spacing.quote_height);
    let card_gap = theme.metric(spacing.card_gap);
    let mut cards = Vec::new();
    let mut y = list.y - scroll;
    for (listed, entry) in panel.listed.iter().enumerate() {
        let hit = &panel.hits[entry.hit];
        let rows = entry.rows(hit);
        let height = card_height_with(&theme, rows);
        if y >= list.y + list.height {
            break;
        }
        if y + height > list.y {
            let area = Area {
                x,
                y,
                width: card_width,
                height,
            };
            let strip = Area {
                x: x + card_padding,
                y: y + card_padding + heading_height + metric(3),
                width: (card_width - card_padding * 2).max(1),
                height: strip_height - metric(6),
            };
            let bins = hit
                .strip
                .iter()
                .enumerate()
                .filter(|(_, bin)| bin.matches > 0)
                .map(|(bin, _)| (bin, strip_bin_area(strip, bin)))
                .collect();
            let quotes = (0..rows)
                .map(|quote| Area {
                    x: x + metric(4),
                    y: y + card_padding
                        + heading_height
                        + strip_height
                        + quote_height * i32::try_from(quote).unwrap_or(0),
                    width: card_width - metric(8),
                    height: quote_height,
                })
                .collect();
            cards.push(ChatSearchCard {
                listed,
                area,
                strip,
                bins,
                quotes,
            });
        }
        y += height + card_gap;
    }
    ChatSearchLayout {
        field,
        controls,
        summary_baseline,
        timeline,
        bars,
        bar_floor,
        bar_room,
        list,
        cards,
        max_scroll,
        scrollbar: Scrollbar {
            x: x + room - scrollbar_width(),
            track_top: list.y,
            track_height: list.height,
            total: i64::from(content),
            visible: i64::from(list.height),
            offset: i64::from(scroll),
        },
    }
}

/// Where stretch `bin` of a strip drawn in `strip` stands. Each one is a
/// little wider than its share, so a stretch holding one match is still
/// something a pointer can land on.
fn strip_bin_area(strip: Area, bin: usize) -> Area {
    let bins = i32::try_from(CHAT_SEARCH_STRIP_BINS).unwrap_or(1);
    let bin = i32::try_from(bin).unwrap_or(0);
    let left = strip.x + strip.width * bin / bins;
    let right = strip.x + strip.width * (bin + 1) / bins;
    Area {
        x: left,
        y: strip.y - metric(3),
        width: (right - left).max(metric(3)),
        height: strip.height + metric(6),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChatSearchChrome {
    pub(crate) caret_visible: bool,
    pub(crate) hovered: Option<ChatSearchAction>,
    pub(crate) now_unix_ms: u64,
}

fn fill_clipped(
    canvas: &mut Canvas<'_>,
    area: Area,
    color: Color,
    clip_top: i32,
    clip_bottom: i32,
) {
    let top = area.y.max(clip_top);
    let bottom = area.y.saturating_add(area.height).min(clip_bottom);
    if bottom > top {
        fill_rect(canvas, area.x, top, area.width, bottom - top, color);
    }
}

pub(crate) fn render_chat_search(
    canvas: &mut Canvas<'_>,
    (width, height): (u32, u32),
    font: &Font,
    sidebar: i32,
    top: i32,
    panel: &ChatSearchPanel,
    chrome: ChatSearchChrome,
) {
    let theme = mutator_theme();
    let layout = chat_search_layout(panel, sidebar, width, height, top);
    draw_search_field(canvas, font, &theme, &layout, panel, chrome.caret_visible);
    let summary_size = theme.text(theme.typography().search.summary);
    let button_text = theme.color(theme.palette().button.on_plain);
    let button_look = looks::search::button();
    for (action, area, label) in &layout.controls {
        let selected = matches!(action, ChatSearchAction::Scope(scope) if *scope == panel.scope);
        draw_skinned_button(
            canvas,
            font,
            *area,
            &button_look,
            State::REST
                .selected(selected)
                .hovered(chrome.hovered == Some(*action)),
            area.y + area.height / 2 + metric(5),
            &fit_text_prefix(font, label, area.width - metric(12), summary_size),
            summary_size,
            button_text,
        );
    }
    draw_summary(canvas, font, &theme, &layout, panel);
    draw_timeline(canvas, font, &theme, &layout, panel, chrome);
    draw_results(canvas, font, &theme, &layout, panel, chrome);
    draw_scrollbar(canvas, layout.scrollbar);
}

fn draw_search_field(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &crate::MutatorTheme,
    layout: &ChatSearchLayout,
    panel: &ChatSearchPanel,
    caret_visible: bool,
) {
    let field = layout.field;
    skins::on(canvas).field(field, &looks::search::field(), State::REST);
    let size = theme.text(theme.typography().search.field);
    let text_left = field.x + metric(12);
    let room = (field.width - metric(24)).max(1);
    let baseline = field.y + field.height / 2 + metric(5);
    let text = panel.query.text();
    if text.is_empty() {
        draw_fitted_text(
            canvas,
            font,
            text_left,
            baseline,
            crate::localization::text("Search all chats, archived ones included"),
            room,
            size,
            theme.color(theme.palette().transcript.find_placeholder),
        );
    }
    crate::ui::paint::text_layout::paint_editor(
        canvas,
        font,
        &panel.query,
        Area {
            x: text_left,
            y: field.y + 6,
            width: (room).max(1),
            height: field.height - 12,
        },
        baseline,
        size,
        theme.color(theme.palette().field.text),
        caret_visible,
    );
}

pub(crate) fn chat_search_summary(panel: &ChatSearchPanel) -> (String, String) {
    let progress = if let Some(stopped) = &panel.stopped {
        stopped.to_string()
    } else if !panel.finished {
        if panel.total == 0 {
            text("Reading chats…").to_owned()
        } else {
            format_message(
                if panel.answered_query.is_empty() {
                    "search.reading"
                } else {
                    "search.searching"
                },
                &[
                    ("searched", &panel.searched.to_string()),
                    ("total", &panel.total.to_string()),
                ],
            )
        }
    } else {
        let mut facts = vec![plural_message(
            "search.searched",
            panel.total as u64,
            &[("count", &panel.total.to_string())],
        )];
        if panel.unreadable > 0 {
            facts.push(plural_message(
                "search.unreadable",
                panel.unreadable as u64,
                &[("count", &panel.unreadable.to_string())],
            ));
        }
        if panel.left_out > 0 {
            facts.push(plural_message(
                "search.left_out",
                panel.left_out as u64,
                &[("count", &panel.left_out.to_string())],
            ));
        }
        facts.join(" · ")
    };
    if panel.answered_query.is_empty() {
        return (String::new(), progress);
    }
    let (matches, chats, archived) = panel.totals();
    let mut found = match (matches, chats) {
        (0, _) if panel.finished => format_message(
            if panel.unreadable > 0 {
                "search.none.readable"
            } else {
                "search.none"
            },
            &[("query", &panel.answered_query)],
        ),
        (0, _) => String::new(),
        (matches, chats) => search_found_label(matches as u64, chats as u64),
    };
    if archived > 0 && panel.scope == ChatSearchScope::Every {
        found.push_str(" · ");
        found.push_str(&plural_message(
            "search.archived",
            archived as u64,
            &[("count", &archived.to_string())],
        ));
    }
    if let Some(period) = panel.period {
        if !found.is_empty() {
            found.push_str(" · ");
            found.push_str(&period.label());
        }
    }
    (found, progress)
}

fn search_found_label(matches: u64, chats: u64) -> String {
    plural_message(
        if chats == 1 {
            "search.found.one_chat"
        } else {
            "search.found.chats"
        },
        matches,
        &[
            ("matches", &matches.to_string()),
            ("chats", &chats.to_string()),
        ],
    )
}

fn draw_summary(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &crate::MutatorTheme,
    layout: &ChatSearchLayout,
    panel: &ChatSearchPanel,
) {
    let palette = theme.palette();
    let (found, progress) = chat_search_summary(panel);
    let size = theme.text(theme.typography().search.summary);
    let progress_width = text_width(font, &progress, size).ceil() as i32;
    let right = layout.timeline.x + layout.timeline.width;
    let no_match = theme.color(palette.transcript.find_no_match);
    draw_text_right_aligned(
        canvas,
        font,
        right,
        layout.summary_baseline,
        &progress,
        size,
        if panel.stopped.is_some() {
            no_match
        } else {
            theme.color(palette.search.label)
        },
    );
    let room = (layout.timeline.width - progress_width - metric(16)).max(0);
    draw_fitted_text(
        canvas,
        font,
        layout.timeline.x,
        layout.summary_baseline,
        &found,
        room,
        size,
        if panel.finished && panel.listed.is_empty() {
            no_match
        } else {
            theme.color(palette.transcript.find_counter)
        },
    );
}

fn draw_timeline(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &crate::MutatorTheme,
    layout: &ChatSearchLayout,
    panel: &ChatSearchPanel,
    chrome: ChatSearchChrome,
) {
    let palette = &theme.palette().search;
    let label_color = theme.color(palette.label);
    let working_color = theme.color(palette.working);
    let archived_color = theme.color(palette.archived);
    let timeline_color = theme.color(palette.timeline);
    let area = layout.timeline;
    skins::on(canvas).card(area, &looks::search::timeline(), State::REST);
    let small = theme.text(theme.typography().search.label);
    let hovered_period = match chrome.hovered {
        Some(ChatSearchAction::Period(period)) => Some(period),
        _ => None,
    };
    let heading = match hovered_period.and_then(|period| {
        layout
            .bars
            .iter()
            .find(|(candidate, _, _)| *candidate == period)
    }) {
        Some((period, _, total)) => format!(
            "{} · {}",
            period.label(),
            search_found_label(u64::from(total.matches()), u64::from(total.chats))
        ),
        None if layout.bars.is_empty() => text("When the chats said it appears here").to_owned(),
        None if panel.period.is_some() => {
            text("Showing one stretch of days · press its bar again or Show all days").to_owned()
        }
        None => text("Matches per day · press a bar to show only those days").to_owned(),
    };
    draw_fitted_text(
        canvas,
        font,
        area.x + metric(10),
        area.y + metric(18),
        &heading,
        area.width - metric(150),
        small,
        label_color,
    );
    if !layout.bars.is_empty() && panel.period.is_none() {
        let swatch_radius = theme.shape().search.legend_swatch;
        let mut right = area.x + area.width - metric(10);
        for (label, color) in [
            (text("archived"), archived_color),
            (text("working"), working_color),
        ] {
            let label_width = text_width(font, label, small).ceil() as i32;
            draw_text(
                canvas,
                font,
                right - label_width,
                area.y + metric(18),
                label,
                small,
                label_color,
            );
            right -= label_width + metric(6);
            rounded_rect(
                canvas,
                right - metric(8),
                area.y + metric(9),
                metric(8),
                metric(8),
                swatch_radius,
                color,
            );
            right -= metric(8) + metric(14);
        }
    }
    let most = layout
        .bars
        .iter()
        .map(|(_, _, total)| total.matches())
        .max()
        .unwrap_or(0)
        .max(1);
    let bar_hover = theme.color(palette.bar_hover);
    let empty_day = theme.color(palette.empty_day);
    let bar_hover_tint = theme.color(palette.bar_hover_tint);
    for (period, bar, total) in &layout.bars {
        let lit = panel
            .period
            .is_none_or(|chosen| chosen.contains(period.first_day));
        let hovered = hovered_period == Some(*period);
        let gap = i32::from(bar.width > metric(3));
        let width = (bar.width - gap).max(1);
        if hovered {
            fill_rect(
                canvas,
                bar.x,
                bar.y - metric(2),
                width,
                bar.height + metric(2),
                bar_hover,
            );
        }
        if total.matches() == 0 {
            fill_rect(canvas, bar.x, layout.bar_floor - 1, width, 1, empty_day);
            continue;
        }
        let scaled = |count: u32| -> i32 {
            if count == 0 {
                0
            } else {
                ((f64::from(count) / f64::from(most)) * f64::from(layout.bar_room))
                    .round()
                    .max(2.0) as i32
            }
        };
        let working = scaled(total.working);
        let archived = scaled(total.archived).min((layout.bar_room - working).max(0));
        let dim = |color: Color| {
            if lit {
                color
            } else {
                mix_color(color, timeline_color, 0.65)
            }
        };
        let bright = |color: Color| {
            if hovered {
                mix_color(color, bar_hover_tint, 0.25)
            } else {
                color
            }
        };
        fill_rect(
            canvas,
            bar.x,
            layout.bar_floor - working,
            width,
            working,
            bright(dim(working_color)),
        );
        fill_rect(
            canvas,
            bar.x,
            layout.bar_floor - working - archived,
            width,
            archived,
            bright(dim(archived_color)),
        );
    }
    let days = i32::try_from(panel.timeline.days.len()).unwrap_or(0);
    if days > 0 {
        let month_tick = theme.color(palette.month_tick);
        let inner = (area.width - metric(20)).max(1);
        let mut last_label_right = i32::MIN;
        for offset in 0..days {
            let day = panel.timeline.first_day + offset;
            let (year, month, date) = civil_from_days(day);
            if date != 1 && offset != 0 {
                continue;
            }
            let x = area.x + metric(10) + inner * offset / days;
            let label = if month == 1 || offset == 0 {
                format!(
                    "{} {:02}",
                    text(MONTH_NAMES[(month as usize + 11) % 12]),
                    year.rem_euclid(100)
                )
            } else {
                text(MONTH_NAMES[(month as usize + 11) % 12]).to_owned()
            };
            if date == 1 {
                fill_rect(canvas, x, layout.bar_floor, 1, metric(5), month_tick);
            }
            if x <= last_label_right + metric(8) {
                continue;
            }
            draw_text(
                canvas,
                font,
                x + metric(3),
                layout.bar_floor + metric(16),
                &label,
                small,
                label_color,
            );
            last_label_right = x + metric(3) + text_width(font, &label, small).ceil() as i32;
        }
        if let Some(today) = local_day_of_ms(chrome.now_unix_ms) {
            if today >= panel.timeline.first_day && today < panel.timeline.first_day + days {
                draw_text_right_aligned(
                    canvas,
                    font,
                    area.x + area.width - metric(10),
                    layout.bar_floor + metric(16),
                    text("today"),
                    small,
                    label_color,
                );
            }
        }
    }
}

fn draw_results(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &crate::MutatorTheme,
    layout: &ChatSearchLayout,
    panel: &ChatSearchPanel,
    chrome: ChatSearchChrome,
) {
    let list = layout.list;
    let clip_top = list.y;
    let clip_bottom = list.y + list.height;
    if panel.listed.is_empty() {
        let message = if panel.query.text().is_empty() {
            text("Type to look through every chat at once. A quote or a mark on a chat's strip opens that chat at the match.")
        } else if panel.finished && panel.answered_query == panel.query.text() {
            text("Nothing found. Ctrl+F still searches the open chat as it is shown.")
        } else {
            ""
        };
        let summary_size = theme.text(theme.typography().search.summary);
        let label_color = theme.color(theme.palette().search.label);
        let mut y = list.y + metric(24);
        for line in wrap_text(
            font,
            message,
            (list.width - metric(20)).max(1),
            summary_size,
        ) {
            draw_text(
                canvas,
                font,
                list.x + metric(10),
                y,
                &line,
                summary_size,
                label_color,
            );
            y += metric(20);
        }
        return;
    }
    let highlighted = panel.highlighted_place();
    let card_look = looks::search::result_card();
    let quote_look = looks::search::quote();
    let quote_marker = theme.color(theme.palette().search.quote_marker);
    for card in &layout.cards {
        let Some((entry, hit)) = panel.result(card.listed) else {
            continue;
        };
        skins::on(canvas)
            .rows(clip_top, clip_bottom)
            .card(card.area, &card_look, State::REST);
        draw_card_heading(canvas, font, theme, card, entry, hit, clip_top, clip_bottom);
        let highlighted_quote = highlighted
            .filter(|(listed, _)| *listed == card.listed)
            .map(|(_, quote)| quote);
        draw_strip(
            canvas,
            theme,
            card,
            hit,
            highlighted_quote.and_then(|row| entry.quote_row(hit, row)),
            match chrome.hovered {
                Some(ChatSearchAction::Strip(listed, bin)) if listed == card.listed => Some(bin),
                _ => None,
            },
            clip_top,
            clip_bottom,
        );
        for (index, quote) in card.quotes.iter().enumerate() {
            // The row the keyboard stands on; the one under the pointer
            // is lit by the window's own hover lift, like every button.
            let lit = highlighted_quote == Some(index);
            skins::on(canvas).rows(clip_top, clip_bottom).button(
                *quote,
                &quote_look,
                State::REST.selected(lit),
            );
            if lit {
                fill_clipped(
                    canvas,
                    Area {
                        x: quote.x,
                        y: quote.y + metric(4),
                        width: metric(3),
                        height: quote.height - metric(8),
                    },
                    quote_marker,
                    clip_top,
                    clip_bottom,
                );
            }
            let (label, words, marks) = if let Some(worktree) = entry.worktree_row(index) {
                (
                    text("Worktree").to_owned(),
                    worktree.id.as_str(),
                    std::slice::from_ref(&worktree.mark),
                )
            } else if let Some(mark) = entry.title_row(hit, index) {
                (
                    crate::ui::view::panels_localization::text("p0687").to_owned(),
                    entry.title.as_str(),
                    std::slice::from_ref(mark),
                )
            } else if let Some(snippet) = entry.quote_row(hit, index) {
                (
                    quote_label(snippet, entry, chrome.now_unix_ms),
                    snippet.text.as_str(),
                    snippet.marks.as_slice(),
                )
            } else {
                continue;
            };
            draw_quote(
                canvas,
                font,
                theme,
                *quote,
                &label,
                words,
                marks,
                lit,
                clip_top,
                clip_bottom,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_card_heading(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &crate::MutatorTheme,
    card: &ChatSearchCard,
    entry: &ListedChat,
    hit: &ChatSearchHit,
    clip_top: i32,
    clip_bottom: i32,
) {
    let palette = &theme.palette().search;
    let card_padding = theme.metric(theme.spacing().search.card_padding);
    let area = card.area;
    let baseline = area.y + card_padding + metric(17);
    let left = area.x + card_padding + metric(4);
    let right = area.x + area.width - card_padding - metric(4);
    let small = theme.text(theme.typography().search.label);
    let key = match (
        hit.matches == 1,
        hit.matched_messages == 1,
        hit.messages == 1,
    ) {
        (true, true, true) => "search.card.111",
        (true, true, false) => "search.card.110",
        (true, false, true) => "search.card.101",
        (true, false, false) => "search.card.100",
        (false, true, true) => "search.card.011",
        (false, true, false) => "search.card.010",
        (false, false, true) => "search.card.001",
        (false, false, false) => "search.card.000",
    };
    // A chat listed for its worktree ID or title alone says nothing to be
    // counted.
    let counts = if hit.matches == 0 {
        String::new()
    } else {
        format_message(
            key,
            &[
                ("matches", &hit.matches.to_string()),
                ("matched", &hit.matched_messages.to_string()),
                ("total", &hit.messages.to_string()),
            ],
        )
    };
    let counts_width = text_width(font, &counts, small).ceil() as i32;
    draw_text_clipped(
        canvas,
        font,
        right - counts_width,
        baseline,
        &counts,
        small,
        theme.color(palette.label),
        clip_top,
        clip_bottom,
    );
    let mut title_right = right - counts_width - metric(14);
    if entry.archived {
        let badge = text("Archived");
        let badge_width = text_width(font, badge, small).ceil() as i32 + metric(14);
        let badge_x = title_right - badge_width;
        rounded_rect_clipped(
            canvas,
            badge_x,
            baseline - metric(15),
            badge_width,
            metric(20),
            theme.shape().search.archived_badge,
            theme.color(palette.archived_badge),
            clip_top,
            clip_bottom,
        );
        draw_text_clipped(
            canvas,
            font,
            badge_x + metric(7),
            baseline - metric(1),
            badge,
            small,
            theme.color(palette.archived_badge_label),
            clip_top,
            clip_bottom,
        );
        title_right = badge_x - metric(10);
    }
    let title_size = theme.text(theme.typography().search.title);
    let shown = fit_text_prefix(font, &entry.title, (title_right - left).max(0), title_size);
    draw_marks(
        canvas,
        font,
        (left, baseline - metric(15), metric(20)),
        &entry.title,
        &shown,
        entry.titled.as_slice(),
        title_size,
        theme.color(theme.palette().transcript.find_match),
        clip_top,
        clip_bottom,
    );
    draw_text_clipped(
        canvas,
        font,
        left,
        baseline,
        &shown,
        title_size,
        theme.color(palette.title),
        clip_top,
        clip_bottom,
    );
}

/// The conversation strip: the whole chat from its first message to its
/// last, marked where it says what was looked for, brighter where it says
/// it more often.
#[allow(clippy::too_many_arguments)]
fn draw_strip(
    canvas: &mut Canvas<'_>,
    theme: &crate::MutatorTheme,
    card: &ChatSearchCard,
    hit: &ChatSearchHit,
    highlighted: Option<&ChatSearchSnippet>,
    hovered_bin: Option<usize>,
    clip_top: i32,
    clip_bottom: i32,
) {
    let palette = theme.palette();
    let strip_track = theme.color(palette.search.strip_track);
    let current_match = theme.color(palette.transcript.find_current_match);
    let strip_mark_tint = theme.color(palette.search.strip_mark_tint);
    let strip = card.strip;
    rounded_rect_clipped(
        canvas,
        strip.x,
        strip.y,
        strip.width,
        strip.height,
        theme.shape().search.strip,
        strip_track,
        clip_top,
        clip_bottom,
    );
    let most = hit
        .strip
        .iter()
        .map(|bin| bin.matches)
        .max()
        .unwrap_or(0)
        .max(1);
    let highlighted_bin =
        highlighted.map(|snippet| crate::chat_search::strip_bin(snippet.ordinal, hit.messages));
    for (bin, area) in &card.bins {
        let StripBin { matches, .. } = hit.strip[*bin];
        let strength = 0.35 + 0.65 * (f64::from(matches) / f64::from(most)) as f32;
        let mut color = mix_color(strip_track, current_match, strength);
        if hovered_bin == Some(*bin) || highlighted_bin == Some(*bin) {
            color = mix_color(current_match, strip_mark_tint, 0.5);
        }
        let mark = Area {
            x: area.x,
            y: strip.y,
            width: area.width.min(strip.x + strip.width - area.x).max(1),
            height: strip.height,
        };
        fill_clipped(canvas, mark, color, clip_top, clip_bottom);
    }
}

fn quote_speaker(snippet: &ChatSearchSnippet, entry: &ListedChat) -> String {
    match snippet.speaker {
        Speaker::User => text("You").to_owned(),
        Speaker::Agent => snippet
            .model
            .map_or_else(|| entry.voice.clone(), AgentModel::full_label),
        Speaker::System | Speaker::Failure => "Mutator".to_owned(),
        Speaker::Instruction => text("Mutator → agent").to_owned(),
    }
}

fn quote_label(snippet: &ChatSearchSnippet, entry: &ListedChat, now_unix_ms: u64) -> String {
    let mut label = quote_speaker(snippet, entry);
    if let (Some(at), Some(now)) = (
        local_civil_time(snippet.at_unix_ms),
        local_civil_time(now_unix_ms),
    ) {
        label.push_str(" · ");
        label.push_str(&crate::localization::message_time(at, now));
    }
    label
}

/// Light `marks` of `words` behind the text about to be drawn at `left`.
/// `shown` is the prefix of `words` that fits, perhaps with an ellipsis of
/// its own; only the marks inside that prefix are drawn.
#[allow(clippy::too_many_arguments)]
fn draw_marks(
    canvas: &mut Canvas<'_>,
    font: &Font,
    (left, top, height): (i32, i32, i32),
    words: &str,
    shown: &str,
    marks: &[std::ops::Range<usize>],
    size: f32,
    color: Color,
    clip_top: i32,
    clip_bottom: i32,
) {
    let kept = if shown.len() == words.len() {
        words.len()
    } else {
        shown
            .strip_suffix('…')
            .map_or(shown.len(), str::len)
            .min(words.len())
    };
    for mark in marks {
        if mark.start >= kept || !words.is_char_boundary(mark.start) {
            continue;
        }
        let end = mark.end.min(kept);
        if !words.is_char_boundary(end) {
            continue;
        }
        let x = left + text_width(font, &words[..mark.start], size).round() as i32;
        let width = text_width(font, &words[mark.start..end], size).round() as i32;
        fill_clipped(
            canvas,
            Area {
                x: x - 1,
                y: top,
                width: width + 2,
                height,
            },
            color,
            clip_top,
            clip_bottom,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_quote(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &crate::MutatorTheme,
    area: Area,
    label: &str,
    words: &str,
    marks: &[std::ops::Range<usize>],
    lit: bool,
    clip_top: i32,
    clip_bottom: i32,
) {
    let palette = theme.palette();
    let typography = &theme.typography().search;
    let baseline = area.y + area.height / 2 + metric(5);
    let small = theme.text(typography.label);
    let size = theme.text(typography.quote);
    let label_width = theme.metric(theme.spacing().search.quote_label_width);
    let label_left = area.x + metric(12);
    draw_text_clipped(
        canvas,
        font,
        label_left,
        baseline,
        &fit_text_prefix(font, label, label_width - metric(14), small),
        small,
        theme.color(palette.search.label),
        clip_top,
        clip_bottom,
    );
    let text_left = label_left + label_width;
    let room = (area.x + area.width - metric(10) - text_left).max(0);
    let shown = fit_text_prefix(font, words, room, size);
    draw_marks(
        canvas,
        font,
        (text_left, area.y + metric(4), area.height - metric(8)),
        words,
        &shown,
        marks,
        size,
        theme.color(if lit {
            palette.transcript.find_current_match
        } else {
            palette.transcript.find_match
        }),
        clip_top,
        clip_bottom,
    );
    draw_text_clipped(
        canvas,
        font,
        text_left,
        baseline,
        &shown,
        size,
        theme.color(palette.search.quote),
        clip_top,
        clip_bottom,
    );
}
