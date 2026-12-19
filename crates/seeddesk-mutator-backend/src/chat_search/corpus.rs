use super::{
    disk::{Blob, Disk, Rows},
    reader, *,
};
use crate::{ActivityEvent, ActivityStatus};
use anyhow::{ensure, Context, Result};
use std::{fs::OpenOptions, os::unix::fs::OpenOptionsExt};

type Revision = (u64, u64, u64, i64, i64, i64, i64);
fn revision(metadata: &fs::Metadata) -> Revision {
    (
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ctime(),
        metadata.ctime_nsec(),
    )
}

struct CorpusChat {
    tail: TranscriptTail,
    namespace: String,
    rows: Rows,
    revision: Option<Revision>,
    created_unix_ms: u64,
    activity_tail: ActivityTail,
    activity_revision: Option<Revision>,
    activity_unreadable: bool,
    activity: Blob,
    cached: Option<Cached>,
}

struct Cached {
    needle: Vec<char>,
    window: Option<Range<u64>>,
    hit: Option<ChatSearchHit>,
    bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Refreshed {
    Ready,
    Partial,
    Unreadable,
}

/// Text arenas, replay metadata and query summaries share one allowance.
/// Growing arenas spill, so cache pressure never excludes a source.
#[derive(Default)]
pub struct ChatSearchCorpus {
    chats: HashMap<String, CorpusChat>,
    disk: Option<Disk>,
    pub(super) bytes: usize,
    limit: Option<usize>,
    next_namespace: u64,
    #[cfg(test)]
    pub(super) records_read: usize,
    #[cfg(test)]
    pub(super) messages_searched: usize,
}

impl ChatSearchCorpus {
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_limit(limit: usize) -> Self {
        Self {
            limit: Some(limit),
            ..Self::default()
        }
    }
    fn limit(&self) -> usize {
        self.limit.unwrap_or(MAX_CHAT_SEARCH_CORPUS_BYTES)
    }

    pub(super) fn retain(&mut self, sources: &[ChatSearchSource]) {
        let listed = sources
            .iter()
            .map(|source| source.identity.as_str())
            .collect::<HashSet<_>>();
        self.chats
            .retain(|identity, _| listed.contains(identity.as_str()));
        self.remeasure();
        if self.chats.is_empty() {
            self.disk = None;
            self.bytes = 0;
        }
    }

    fn remeasure(&mut self) {
        self.bytes = self
            .chats
            .values()
            .filter_map(|chat| chat.cached.as_ref())
            .map(|cached| cached.bytes)
            .sum::<usize>()
            + self.disk.as_ref().map_or(0, Disk::retained_bytes);
    }

    #[cfg(test)]
    pub(super) fn refresh(&mut self, source: &ChatSearchSource) -> Refreshed {
        self.refresh_observed(source, |_| Ok(true))
    }

    #[cfg(test)]
    pub(super) fn refresh_observed(
        &mut self,
        source: &ChatSearchSource,
        mut ready: impl FnMut(&TranscriptTail) -> Result<bool>,
    ) -> Refreshed {
        let result = self.refresh_current(source, &mut || true);
        if let Some(chat) = self.chats.get(&source.identity) {
            if ready(&chat.tail).is_err() {
                return Refreshed::Partial;
            }
        }
        result
    }

    pub(super) fn refresh_current(
        &mut self,
        source: &ChatSearchSource,
        current: &mut impl FnMut() -> bool,
    ) -> Refreshed {
        match self.refresh_inner(source, current) {
            Ok(false) => Refreshed::Ready,
            Ok(true) => Refreshed::Partial,
            Err(_) if self.chats.contains_key(&source.identity) => Refreshed::Partial,
            Err(_) => Refreshed::Unreadable,
        }
    }

    fn refresh_inner(
        &mut self,
        source: &ChatSearchSource,
        current: &mut impl FnMut() -> bool,
    ) -> Result<bool> {
        let metadata = match fs::symlink_metadata(&source.path) {
            Ok(metadata) => metadata,
            Err(error) => {
                self.chats.remove(&source.identity);
                self.remeasure();
                return Err(error.into());
            }
        };
        let same = self.chats.get(&source.identity).is_some_and(|chat| {
            chat.tail.path == source.path
                && chat.tail.device == metadata.dev()
                && chat.tail.inode == metadata.ino()
        });
        if !same {
            self.chats.remove(&source.identity);
            self.remeasure();
            let tail = TranscriptTail::open(&source.path)?;
            if self.disk.is_none() {
                self.disk = Some(Disk::new(
                    source.path.parent().context("chat log has no directory")?,
                    self.limit().saturating_sub(self.bytes),
                )?);
            }
            self.next_namespace += 1;
            self.chats.insert(
                source.identity.clone(),
                CorpusChat {
                    tail,
                    namespace: self.next_namespace.to_string(),
                    rows: Rows::default(),
                    revision: None,
                    created_unix_ms: 0,
                    activity_tail: ActivityTail::new(source.activity_path.clone()),
                    activity_revision: None,
                    activity_unreadable: false,
                    activity: Blob::default(),
                    cached: None,
                },
            );
        }
        let disk = self
            .disk
            .as_ref()
            .context("search storage is unavailable")?;
        let chat = self.chats.get_mut(&source.identity).unwrap();
        let stamp = revision(&metadata);
        if !chat.tail.corrupt && chat.revision != Some(stamp) {
            chat.cached = None;
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
                .open(&source.path)?;
            let actual = file.metadata()?;
            ensure!(
                actual.is_file()
                    && actual.uid() == unsafe { libc::geteuid() }
                    && actual.dev() == chat.tail.device
                    && actual.ino() == chat.tail.inode,
                "chat log was replaced"
            );
            if actual.len() < chat.tail.committed_position {
                chat.tail.corrupt = true;
            } else {
                let end = reader::complete_end(
                    &file,
                    chat.tail.committed_position,
                    actual.len(),
                    current,
                )?;
                let result = {
                    let cancellation = std::cell::RefCell::new(&mut *current);
                    let mut input_current = || (cancellation.borrow_mut())();
                    reader::records(
                        file,
                        chat.tail.committed_position,
                        end,
                        disk,
                        &mut input_current,
                        |position, record, text| {
                            if let TranscriptRecord::Created {
                                created_unix_ms, ..
                            } = record
                            {
                                chat.created_unix_ms = created_unix_ms;
                            }
                            disk.apply(
                                &chat.namespace,
                                &mut chat.rows,
                                &record,
                                text,
                                &mut || (cancellation.borrow_mut())(),
                            )?;
                            chat.tail.committed_position = position;
                            chat.tail.position = position;
                            #[cfg(test)]
                            {
                                self.records_read += 1;
                            }
                            Ok(())
                        },
                    )
                };
                if let Err(error) = result {
                    // Cancellation leaves the committed projection reusable;
                    // malformed JSON stops at the last accepted record.
                    if !current() {
                        return Err(error);
                    }
                    chat.tail.corrupt = true;
                }
                chat.revision = Some(revision(&actual));
            }
        }
        let activity_revision = fs::symlink_metadata(&source.activity_path)
            .ok()
            .as_ref()
            .map(revision);
        if activity_revision != chat.activity_revision
            || chat.activity_tail.path != source.activity_path
        {
            chat.cached = None;
            let replaced = chat.activity_tail.path != source.activity_path
                || activity_revision.map(|r| (r.0, r.1))
                    != chat.activity_revision.map(|r| (r.0, r.1))
                || chat.activity_unreadable;
            let mut activity = if replaced {
                ActivityView::default()
            } else {
                load_activity(disk, chat.activity)?
            };
            if replaced {
                chat.activity_tail = ActivityTail::new(source.activity_path.clone());
                chat.activity_unreadable = false;
            }
            loop {
                reader::check(current)?;
                let (events, problem) = chat
                    .activity_tail
                    .take_complete_lines(&source.identity, MAX_ACTIVITY_LOG_LINE_BYTES + 1);
                for event in &events {
                    activity.apply(event);
                }
                if problem.is_some() {
                    chat.activity_unreadable = true;
                }
                if problem.is_some()
                    || !chat.activity_tail.has_immediate_work()
                    || events.is_empty()
                {
                    break;
                }
            }
            chat.activity = save_activity(disk, &activity)?;
            // Retain the durable cursor, release every per-chat byte buffer.
            chat.activity_tail.defer_pending();
            chat.activity_revision = activity_revision;
        }
        let partial = chat.tail.corrupt || chat.activity_unreadable;
        self.remeasure();
        Ok(partial)
    }

    #[cfg(test)]
    pub(super) fn search(
        &mut self,
        identity: &str,
        needle: &[char],
        window: Option<&Range<u64>>,
    ) -> Option<ChatSearchHit> {
        self.search_current(identity, needle, window, &mut || true)
            .unwrap()
    }

    pub(super) fn search_current(
        &mut self,
        identity: &str,
        needle: &[char],
        window: Option<&Range<u64>>,
        current: &mut impl FnMut() -> bool,
    ) -> Result<Option<ChatSearchHit>> {
        let Some(chat) = self.chats.get(identity) else {
            return Ok(None);
        };
        if let Some(cached) = &chat.cached {
            if cached.needle == needle && cached.window.as_ref() == window {
                return Ok(cached.hit.clone());
            }
        }
        let disk = self
            .disk
            .as_ref()
            .context("search storage is unavailable")?;
        let summaries = self
            .chats
            .values()
            .filter_map(|chat| chat.cached.as_ref())
            .map(|cached| cached.bytes)
            .sum::<usize>();
        disk.allowance(self.limit().saturating_sub(summaries))?;
        let mut builder = HitBuilder::new(identity, chat.rows.count, chat.created_unix_ms);
        let mut at = chat.rows.first;
        let mut ordinal = 0;
        let mut matcher = Matcher::new(needle);
        while at != 0 {
            reader::check(current)?;
            let row = disk.row(at)?;
            let mut scan = matcher.scan();
            disk.visit(&row, |part| {
                reader::check(current)?;
                scan.feed(part)
            })?;
            let (count, first) = scan.finish()?;
            let quote = if builder.wants_snippet(row.at, window) {
                first
                    .clone()
                    .map(|range| -> Result<_> {
                        // Enough original characters on either side, including a
                        // maximum-length query, without copying the whole row.
                        let start = range.start.saturating_sub(EXCERPT_LEAD_CHARACTERS * 4 + 3);
                        let end = range
                            .end
                            .saturating_add(EXCERPT_CHARACTERS * 4 + 3)
                            .min(usize::try_from(row.len)?);
                        let (text, adjusted_start) = disk.portion(&row, start..end)?;
                        let (mut quote, _) = excerpt(
                            &text,
                            range.start - adjusted_start..range.end - adjusted_start,
                            needle,
                        );
                        if adjusted_start > 0 && !quote.starts_with('…') {
                            quote.insert(0, '…');
                        }
                        if end < row.len as usize && !quote.ends_with('…') {
                            quote.push('…');
                        }
                        let marks = marks(&quote, needle);
                        Ok((quote, marks))
                    })
                    .transpose()?
            } else {
                None
            };
            builder.message(
                ordinal,
                row.speaker(),
                row.model,
                row.at,
                count,
                first,
                quote,
                true,
                window,
            );
            at = row.next;
            ordinal += 1;
            #[cfg(test)]
            {
                self.messages_searched += 1;
            }
        }
        let activity = load_activity(disk, chat.activity)?;
        for activity in &activity.retained {
            reader::check(current)?;
            let ordinal = if let Some(after) = activity.after_transcript_ordinal {
                after
            } else {
                let mut ordinal = 0;
                let mut at = chat.rows.first;
                while at != 0 {
                    reader::check(current)?;
                    let row = disk.row(at)?;
                    if row.at.is_some_and(|at| at > activity.started_unix_ms) {
                        break;
                    }
                    ordinal += 1;
                    at = row.next;
                }
                ordinal
            }
            .saturating_sub(1)
            .min(chat.rows.count.saturating_sub(1));
            let text = activity.search_text();
            let (count, first) = matcher.matches(&text);
            let quote = first
                .clone()
                .filter(|_| builder.wants_snippet(Some(activity.started_unix_ms), window))
                .map(|first| excerpt(&text, first, needle));
            builder.message(
                ordinal,
                Speaker::Agent,
                Some(activity.model),
                Some(activity.started_unix_ms),
                count,
                first,
                quote,
                false,
                window,
            );
        }
        let hit = builder.finish();
        // A full allowance affects reuse only; every source was searched.
        let bytes = std::mem::size_of::<Cached>()
            + std::mem::size_of_val(needle)
            + hit.as_ref().map_or(0, |hit| {
                std::mem::size_of::<ChatSearchHit>() + hit.retained_bytes()
            });
        let previous = self.chats[identity]
            .cached
            .as_ref()
            .map_or(0, |cached| cached.bytes);
        let retained_summaries = summaries.saturating_sub(previous);
        if retained_summaries.saturating_add(bytes) <= self.limit() {
            disk.allowance(
                self.limit()
                    .saturating_sub(retained_summaries)
                    .saturating_sub(bytes),
            )?;
            self.chats.get_mut(identity).unwrap().cached = Some(Cached {
                needle: needle.to_vec(),
                window: window.cloned(),
                hit: hit.clone(),
                bytes,
            });
        } else {
            self.chats.get_mut(identity).unwrap().cached = None;
        }
        self.remeasure();
        Ok(hit)
    }

    #[cfg(test)]
    pub(super) fn data_bytes_for_test(&self) -> u64 {
        self.disk.as_ref().map_or(0, |disk| disk.data.len())
    }

    #[cfg(test)]
    pub(super) fn arena_bytes_for_test(&self) -> usize {
        self.disk.as_ref().map_or(0, Disk::retained_bytes)
    }

    #[cfg(test)]
    pub(super) fn cache_io_bytes(&self) -> (u64, u64) {
        self.disk.as_ref().map_or((0, 0), Disk::io_bytes)
    }

    #[cfg(test)]
    pub(super) fn cache_file_identities(&self) -> Vec<(u64, u64)> {
        self.disk
            .as_ref()
            .map_or_else(Vec::new, Disk::file_identities)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn held_chats(&self) -> usize {
        self.chats.len()
    }
}

// Apply starts before terminal events when checkpointing, since terminals alone never create an
// activity.
fn save_activity(disk: &Disk, view: &ActivityView) -> Result<Blob> {
    let events = view
        .retained
        .iter()
        .map(|activity| {
            (
                ActivityEvent {
                    model: activity.model,
                    backend: activity.backend,
                    turn: activity.turn,
                    call: activity.call.clone(),
                    status: ActivityStatus::Started,
                    category: Some(activity.category),
                    tool: Some(activity.tool.clone()),
                    summary: Some(activity.summary.clone()),
                    command: activity.command.clone(),
                    command_truncated: activity.command_truncated,
                    commentary: activity.commentary.clone(),
                    target: activity.target.clone(),
                    result_bytes: activity.result_bytes,
                    after_transcript_ordinal: activity.after_transcript_ordinal,
                    at_unix_ms: activity.started_unix_ms,
                },
                activity.status,
                activity.updated_unix_ms,
            )
        })
        .collect::<Vec<_>>();
    disk.store(&serde_json::to_vec(&(view.total, events))?)
}

fn load_activity(disk: &Disk, blob: Blob) -> Result<ActivityView> {
    let mut view = ActivityView::default();
    if blob.len == 0 {
        return Ok(view);
    }
    let (total, events): (usize, Vec<(ActivityEvent, ActivityStatus, u64)>) =
        serde_json::from_slice(&disk.load(blob)?)?;
    for (event, status, updated) in events {
        view.apply(&event);
        let activity = view
            .retained
            .last_mut()
            .context("activity checkpoint is empty")?;
        activity.status = status;
        activity.updated_unix_ms = updated;
    }
    view.total = total;
    Ok(view)
}
