use super::super::{
    limits::{
        MANAGER_ACTIVITY_BYTES_PER_FEED, MANAGER_ACTIVITY_LINES_PER_FEED, MANAGER_CHILD_LINE_LIMIT,
        MANAGER_CHILD_METADATA_BYTES, MANAGER_CHILD_RETAINED_BYTES, MANAGER_ENTRY_TITLE_BYTES,
        MANAGER_MODEL_RETAINED_BYTES, MANAGER_NOTE_RETAINED_BYTES,
    },
    presentation::{
        manager_activity_episode_title, manager_activity_source, manager_episode_title,
        manager_event_is_milestone, manager_event_summary, manager_event_timestamp,
        manager_phase_event_detail, manager_phase_name, manager_text_lines,
    },
};
use super::{
    bounded_manager_identity, bounded_manager_path, bounded_manager_text, ManagerChild,
    ManagerEntry, ManagerEntryKind, ManagerNote, ManagerOutcome, ManagerSegment, MergeManagerModel,
    MANAGER_UNNAMED_EPISODE,
};
use crate::manager::{
    canonical_manager_text, manager_activity_episode_message, manager_activity_message,
    manager_episode_message, manager_event_title_message, ProposalSubject,
};
use crate::{manager_event_headline, MAX_AGENT_DIAGNOSTIC_BYTES};
use seeddesk_locale::messages::OwnedMessage;
use seeddesk_workflow::merge_manager_protocol::{ActivityStream, ManagerEvent, ManagerEventKind};
use std::{collections::VecDeque, mem};

impl MergeManagerModel {
    /// Attaches child activity lines to the parent entry (never separate entries) and deduplicates
    /// lines already held during snapshot reconnect replays.
    pub fn apply_activity(&mut self, activity: &ActivityStream) {
        let stream_id = bounded_manager_identity(&activity.stream_id, MANAGER_CHILD_METADATA_BYTES);
        let (entry_index, segment_index) = match self.child_position(&stream_id) {
            Some(position) => position,
            None => {
                let Some(position) = self.begin_child(activity) else {
                    return;
                };
                position
            }
        };
        self.change_entry(entry_index, |entry| {
            take_in_activity(entry, segment_index, activity);
        });
        self.forget_old_entries();
    }

    /// Opens a child stream in the current entry, or creates a temporary entry if a mid-run
    /// reconnect delivers child activity before its phase history arrives.
    fn begin_child(&mut self, activity: &ActivityStream) -> Option<(usize, usize)> {
        let entry_index = match self.current_position() {
            Some(index) => index,
            None => {
                let title =
                    canonical_manager_text(|| manager_activity_episode_title(&activity.source));
                self.open_episode(
                    &title,
                    Some(manager_activity_episode_message(&activity.source)),
                    activity.started_unix_ms,
                )
            }
        };
        let stream_id = bounded_manager_identity(&activity.stream_id, MANAGER_CHILD_METADATA_BYTES);
        let child = ManagerChild {
            stream_id: stream_id.clone(),
            label: bounded_manager_text(
                &canonical_manager_text(|| manager_activity_source(&activity.source)),
                MANAGER_CHILD_METADATA_BYTES,
            ),
            label_source: Some(manager_activity_message(&activity.source)),
            output_path: bounded_manager_path(&activity.output_path, MANAGER_CHILD_METADATA_BYTES),
            finished: activity.finished,
            lines: VecDeque::new(),
            highest_sequence: 0,
        };
        let segment_index = self
            .change_entry(entry_index, |entry| {
                entry.body.push(ManagerSegment::Child(child));
                entry.trim_retained_body();
                entry.body.iter().rposition(|segment| {
                    matches!(segment, ManagerSegment::Child(child) if child.stream_id == stream_id)
                })
            })
            .flatten()?;
        Some((entry_index, segment_index))
    }

    pub(super) fn apply_event_to_history(&mut self, event: &ManagerEvent) {
        match &event.kind {
            // Phase changes delimit entries and name the new entry that subsequent records join,
            // rather than appending to the previous entry.
            ManagerEventKind::PhaseChanged { to, .. } => {
                self.enter_phase(
                    &canonical_manager_text(|| manager_episode_title(to)),
                    manager_episode_message(to),
                    event.timestamp_unix_ms,
                );
                let detail = canonical_manager_text(|| manager_phase_event_detail(to));
                if detail
                    != canonical_manager_text(|| {
                        format!("Phase changed to {}", manager_phase_name(to))
                    })
                {
                    self.note(detail, event.timestamp_unix_ms);
                }
            }
            kind if manager_event_is_milestone(kind) => {
                self.push_milestone_with_source(
                    event.event_id,
                    canonical_manager_text(|| manager_event_summary(kind)),
                    manager_event_title_message(kind),
                    ProposalSubject::of(kind),
                    event.timestamp_unix_ms,
                );
            }
            kind => self.note(
                canonical_manager_text(|| manager_event_summary(kind)),
                event.timestamp_unix_ms,
            ),
        }
        self.record_outcome(&event.kind);
        self.forget_old_entries();
    }

    /// Starts or reuses the current phase entry; re-announced phases with changed payloads and
    /// phases whose child arrived first on mid-run reconnect must coalesce into one row.
    fn enter_phase(&mut self, title: &str, source: OwnedMessage, timestamp_unix_ms: u64) {
        if let Some(mut index) = self.newest_position() {
            let entry = &self.entries[index];
            if matches!(entry.kind, ManagerEntryKind::Episode)
                && entry.title_source.as_ref() == Some(&source)
            {
                let key = entry.key;
                if timestamp_unix_ms < entry.timestamp_unix_ms {
                    // Mid-run connects deliver the running child before the replayed phase event,
                    // so backdate to phase start.
                    self.change_entry(index, |entry| {
                        entry.timestamp_unix_ms = timestamp_unix_ms;
                        entry.timestamp =
                            canonical_manager_text(|| manager_event_timestamp(timestamp_unix_ms));
                    });
                    index = self.restore_order(index);
                }
                self.entries[index].running = true;
                self.current = Some(key);
                return;
            }
        }
        self.close_current();
        self.open_episode(title, Some(source), timestamp_unix_ms);
    }

    fn open_episode(
        &mut self,
        title: &str,
        title_source: Option<OwnedMessage>,
        timestamp_unix_ms: u64,
    ) -> usize {
        let (key, position) = self.push_entry(ManagerEntry {
            key: 0,
            kind: ManagerEntryKind::Episode,
            title: bounded_manager_text(title, MANAGER_ENTRY_TITLE_BYTES),
            title_source,
            proposal: None,
            timestamp_unix_ms,
            timestamp: canonical_manager_text(|| manager_event_timestamp(timestamp_unix_ms)),
            outcome: ManagerOutcome::Unreported,
            running: true,
            body: Vec::new(),
            lines: 0,
        });
        self.current = Some(key);
        position
    }

    /// Adds a point-in-time milestone entry; retains its full text (e.g., single-event failures)
    /// and never becomes `current` for subsequent records.
    #[cfg(any(test, feature = "test-support"))]
    pub fn push_milestone(&mut self, event_id: u64, summary: String, timestamp_unix_ms: u64) {
        self.push_milestone_with_source(event_id, summary, None, None, timestamp_unix_ms);
    }

    fn push_milestone_with_source(
        &mut self,
        event_id: u64,
        summary: String,
        title_source: Option<OwnedMessage>,
        proposal: Option<ProposalSubject>,
        timestamp_unix_ms: u64,
    ) {
        let summary = bounded_manager_text(&summary, MANAGER_NOTE_RETAINED_BYTES);
        let timestamp = canonical_manager_text(|| manager_event_timestamp(timestamp_unix_ms));
        let title =
            bounded_manager_text(manager_event_headline(&summary), MANAGER_ENTRY_TITLE_BYTES);
        let lines = manager_text_lines(&summary);
        let mut entry = ManagerEntry {
            key: 0,
            kind: ManagerEntryKind::Milestone { event_id },
            title,
            title_source,
            proposal,
            timestamp_unix_ms,
            timestamp: timestamp.clone(),
            outcome: ManagerOutcome::Unreported,
            running: false,
            body: vec![ManagerSegment::Note(ManagerNote {
                timestamp,
                text: summary,
            })],
            lines,
        };
        entry.trim_retained_body();
        self.push_entry(entry);
    }

    fn note(&mut self, text: String, timestamp_unix_ms: u64) {
        let text = bounded_manager_text(&text, MANAGER_NOTE_RETAINED_BYTES);
        let index = match self.current_position() {
            Some(index) => index,
            None => self.open_episode(
                MANAGER_UNNAMED_EPISODE,
                Some(seeddesk_mutator_locale::panels::message(
                    "manager.unnamed",
                    &[],
                )),
                timestamp_unix_ms,
            ),
        };
        self.change_entry(index, |entry| {
            entry.lines = entry.lines.saturating_add(manager_text_lines(&text));
            entry.body.push(ManagerSegment::Note(ManagerNote {
                timestamp: canonical_manager_text(|| manager_event_timestamp(timestamp_unix_ms)),
                text,
            }));
            entry.trim_retained_body();
        });
    }

    fn record_outcome(&mut self, kind: &ManagerEventKind) {
        let outcome = match kind {
            ManagerEventKind::ValidationFinished { success, .. } => {
                if *success {
                    ManagerOutcome::Succeeded
                } else {
                    ManagerOutcome::Failed
                }
            }
            _ => return,
        };
        if let Some(index) = self.current_position() {
            self.entries[index].outcome = outcome;
        }
    }

    pub(super) fn close_current(&mut self) {
        if let Some(index) = self.current_position() {
            self.entries[index].running = false;
        }
        self.current = None;
    }

    /// Inserts `entry` in timestamp order (returning `(key, index)`); needed because mid-run
    /// reconnects deliver the running child before replayed history.
    fn push_entry(&mut self, entry: ManagerEntry) -> (u64, usize) {
        let key = self.next_key;
        self.next_key = self.next_key.saturating_add(1);
        let entry = ManagerEntry {
            key,
            title: bounded_manager_text(&entry.title, MANAGER_ENTRY_TITLE_BYTES),
            ..entry
        };
        self.entry_bytes = self.entry_bytes.saturating_add(entry.retained_bytes());
        let position = self
            .entries
            .partition_point(|held| held.timestamp_unix_ms <= entry.timestamp_unix_ms);
        self.entries.insert(position, entry);
        (key, position)
    }

    /// Move the entry at `index`, whose beginning has just moved earlier, to
    /// where that beginning places it, and answer where that is.
    fn restore_order(&mut self, index: usize) -> usize {
        let Some(entry) = self.entries.remove(index) else {
            return index;
        };
        let position = self
            .entries
            .partition_point(|held| held.timestamp_unix_ms <= entry.timestamp_unix_ms);
        self.entries.insert(position, entry);
        position
    }

    /// Mutates `entries[index]` and updates `entry_bytes` incrementally so per-event byte
    /// accounting stays O(1) in entry length regardless of list size.
    fn change_entry<R>(
        &mut self,
        index: usize,
        change: impl FnOnce(&mut ManagerEntry) -> R,
    ) -> Option<R> {
        let entry = self.entries.get_mut(index)?;
        let before = entry.retained_bytes();
        let result = change(entry);
        let after = entry.retained_bytes();
        self.entry_bytes = self
            .entry_bytes
            .saturating_sub(before)
            .saturating_add(after);
        Some(result)
    }

    pub(super) fn current_position(&self) -> Option<usize> {
        let current = self.current?;
        self.entries.iter().rposition(|entry| entry.key == current)
    }

    fn newest_position(&self) -> Option<usize> {
        self.entries.len().checked_sub(1)
    }

    fn child_position(&self, stream_id: &str) -> Option<(usize, usize)> {
        self.entries
            .iter()
            .enumerate()
            .rev()
            .find_map(|(entry_index, entry)| {
                entry
                    .body
                    .iter()
                    .enumerate()
                    .rev()
                    .find_map(|(segment_index, segment)| match segment {
                        ManagerSegment::Child(child) if child.stream_id == stream_id => {
                            Some((entry_index, segment_index))
                        }
                        _ => None,
                    })
            })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn retained_bytes(&self) -> usize {
        self.history_retained_bytes()
            .saturating_add(self.snapshot_retained_bytes)
    }

    pub fn history_retained_bytes(&self) -> usize {
        self.phase
            .len()
            .saturating_add(self.note.as_ref().map_or(0, String::len))
            .saturating_add(
                self.phase_source
                    .as_ref()
                    .map_or(0, OwnedMessage::retained_bytes),
            )
            .saturating_add(self.boot_id.as_ref().map_or(0, String::len))
            .saturating_add(
                self.entries
                    .capacity()
                    .saturating_mul(mem::size_of::<ManagerEntry>()),
            )
            .saturating_add(self.entry_bytes)
    }

    /// What every entry retains, measured again from nothing rather than
    /// kept up to date, which is what the kept total must always equal.
    #[cfg(any(test, feature = "test-support"))]
    pub fn measured_entry_bytes(&self) -> usize {
        self.entries.iter().map(ManagerEntry::retained_bytes).sum()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn kept_entry_bytes(&self) -> usize {
        self.entry_bytes
    }

    /// Evicts oldest entries by byte budget only (never age or count); `self.current` can sit at
    /// index 0 after milestones and must never be evicted.
    pub(super) fn forget_old_entries(&mut self) {
        while self.history_retained_bytes() > MANAGER_MODEL_RETAINED_BYTES {
            let current = self.current;
            let Some(oldest) = self
                .entries
                .iter()
                .position(|entry| Some(entry.key) != current)
            else {
                // A lone current entry has already been reduced by its own
                // strict body and title ceilings, so there is no safe entry
                // left to evict.
                break;
            };
            if let Some(entry) = self.entries.remove(oldest) {
                self.entry_bytes = self.entry_bytes.saturating_sub(entry.retained_bytes());
            }
        }
    }

    pub(super) fn forget_all_entries(&mut self) {
        self.entries.clear();
        self.entry_bytes = 0;
    }
}

fn take_in_activity(entry: &mut ManagerEntry, segment_index: usize, activity: &ActivityStream) {
    let Some(ManagerSegment::Child(child)) = entry.body.get_mut(segment_index) else {
        return;
    };
    let held = child.highest_sequence;
    let mut observed_highest = activity
        .lines
        .last()
        .map_or(held, |line| held.max(line.sequence));
    let mut retained_bytes = 0;
    let mut retained =
        Vec::with_capacity(activity.lines.len().min(MANAGER_ACTIVITY_LINES_PER_FEED));
    // Inspect only the newest `MANAGER_ACTIVITY_LINES_PER_FEED` lines so an oversized peer feed
    // cannot stall a Wayland turn; sequence numbers still advance and full output stays in the
    // stream log.
    for line in activity
        .lines
        .iter()
        .rev()
        .take(MANAGER_ACTIVITY_LINES_PER_FEED)
    {
        if line.sequence <= held {
            continue;
        }
        observed_highest = observed_highest.max(line.sequence);
        let remaining = MANAGER_ACTIVITY_BYTES_PER_FEED.saturating_sub(retained_bytes);
        if remaining == 0 {
            break;
        }
        let text = bounded_manager_text(&line.text, remaining.min(MAX_AGENT_DIAGNOSTIC_BYTES));
        retained_bytes = retained_bytes.saturating_add(text.len());
        retained.push((line.sequence, text));
    }
    retained.reverse();
    for (sequence, text) in retained {
        child.lines.push_back((sequence, text));
        while child.lines.len() > MANAGER_CHILD_LINE_LIMIT
            || child
                .lines
                .iter()
                .map(|(_, line)| line.len())
                .sum::<usize>()
                > MANAGER_CHILD_RETAINED_BYTES
        {
            child.lines.pop_front();
        }
    }
    child.highest_sequence = observed_highest;
    child.finished = activity.finished;
    let newly_observed = observed_highest.saturating_sub(held);
    entry.lines = entry
        .lines
        .saturating_add(usize::try_from(newly_observed).unwrap_or(usize::MAX));
    entry.trim_retained_body();
}
