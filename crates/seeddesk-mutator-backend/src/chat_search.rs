//! Window holds only short tails, so a worker replays durable logs once into bounded arenas that
//! spill to disk. Searches use `find_folded` char-by-char to match the in-chat find bar.

use crate::events::mpsc;
use crate::{
    find_folded, folded, mutator_panic_detail, ActivityTail, ActivityView, AgentModel, Speaker,
    TranscriptRecord, TranscriptTail, MAX_ACTIVITY_LOG_LINE_BYTES, MAX_TRANSCRIPT_FIND_BYTES,
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    ops::Range,
    os::unix::fs::MetadataExt,
    path::PathBuf,
    sync::Arc,
    thread,
    time::UNIX_EPOCH,
};

#[cfg(any(test, feature = "test-support"))]
use crate::ChatMessage;

mod corpus;
mod disk;
mod matching;
mod reader;
mod storage;
pub use corpus::ChatSearchCorpus;
use corpus::Refreshed;
pub use matching::Matcher;
use matching::{marks, HitBuilder};

#[cfg(test)]
mod tests;

/// How many stretches a conversation strip is divided into. Each stretch
/// stands for the same share of the conversation's messages, so a strip says
/// where in a chat the words were said whatever its length.
pub const CHAT_SEARCH_STRIP_BINS: usize = 48;
/// How many matching messages a result quotes. More would turn the list into
/// the conversations themselves; the strip shows where the rest stand and
/// opening the chat reaches every one of them.
pub const CHAT_SEARCH_SNIPPETS: usize = 3;
/// How much of a message stands before the match it quotes, and how much a
/// quote holds in all, in characters.
const EXCERPT_LEAD_CHARACTERS: usize = 48;
const EXCERPT_CHARACTERS: usize = 220;
/// The retained search-cache allowance. Overflow text and index metadata stay
/// on disposable disk storage; the allowance never limits source coverage.
pub const MAX_CHAT_SEARCH_CORPUS_BYTES: usize = 512 * 1024 * 1024;
/// How many chats the worker looks through between two progress reports, so
/// the window's count of chats searched moves while a cold store is read.
const CHAT_SEARCH_REPORT_EVERY: usize = 32;
/// How many found chats the worker gathers before it hands them over, so the
/// first results reach the window without waiting for the next report.
const CHAT_SEARCH_HITS_PER_REPORT: usize = 8;
/// How many reports may wait for the window. The worker waits rather than
/// read ahead of a window that has stopped taking them.
const CHAT_SEARCH_EVENT_CAPACITY: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatSearchSource {
    pub identity: String,
    pub path: PathBuf,
    pub activity_path: PathBuf,
}

#[derive(Clone, Debug)]
pub struct ChatSearchRequest {
    /// Which of the window's searches this is. Every report names it, so a
    /// report for a query the reader has since typed past is recognized and
    /// dropped.
    pub generation: u64,
    /// What to look for. An empty query searches nothing, and only reads the
    /// logs, which is how opening the panel gets reading started before the
    /// first character is typed.
    pub query: String,
    /// The stretch of time, in Unix milliseconds, whose messages a result
    /// counts and quotes. Every match still reaches [`ChatSearchHit::hours`],
    /// so a timeline narrowed to one day still shows all the others.
    pub window: Option<Range<u64>>,
    pub sources: Arc<[ChatSearchSource]>,
}

#[derive(Debug)]
pub enum ChatSearchEvent {
    Found {
        generation: u64,
        searched: usize,
        total: usize,
        hits: Vec<ChatSearchHit>,
    },
    Finished {
        generation: u64,
        total: usize,
        unreadable: usize,
        /// Protocol-retained field; always 0 because cache pressure spills to disk.
        left_out: usize,
    },
    Stopped {
        reason: String,
    },
}

/// One stretch of a conversation strip: how many matches fall in it, and the
/// first message they stand in, which is where a press on it opens the chat.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StripBin {
    pub matches: u32,
    pub first: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatSearchSnippet {
    /// The message's place in the whole conversation, counted from its first
    /// message, which is the ordinal its transcript holds it under.
    pub ordinal: usize,
    /// Original UTF-8 byte offset of this message's first match.
    pub byte: usize,
    pub speaker: Speaker,
    pub model: Option<AgentModel>,
    /// When the message was written; a message recorded without a time
    /// carries the time of the message before it.
    pub at_unix_ms: u64,
    /// One line of the message around its first match, whitespace collapsed,
    /// with an ellipsis wherever the message goes on.
    pub text: String,
    /// The matches standing in [`Self::text`], as byte ranges of it.
    pub marks: Vec<Range<usize>>,
    pub matches: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatSearchHit {
    pub identity: String,
    /// How many messages the conversation holds in all.
    pub messages: usize,
    /// The matches inside the request's window, and the messages they stand
    /// in. Both are zero for a chat whose every match lies outside it.
    pub matches: usize,
    pub matched_messages: usize,
    /// When the newest matching message inside the window was written.
    pub latest_unix_ms: u64,
    /// Where in the conversation the window's matches stand, in
    /// [`CHAT_SEARCH_STRIP_BINS`] stretches.
    pub strip: Vec<StripBin>,
    /// The first [`CHAT_SEARCH_SNIPPETS`] matching messages inside the
    /// window, in the order the conversation holds them.
    pub snippets: Vec<ChatSearchSnippet>,
    /// (hour_since_epoch, match_count) over the whole conversation, oldest first.
    pub hours: Vec<(u32, u32)>,
}

impl ChatSearchHit {
    /// The bytes this result holds beyond its own size.
    pub fn retained_bytes(&self) -> usize {
        self.identity
            .capacity()
            .saturating_add(self.strip.capacity() * std::mem::size_of::<StripBin>())
            .saturating_add(self.hours.capacity() * std::mem::size_of::<(u32, u32)>())
            .saturating_add(
                self.snippets
                    .iter()
                    .map(|snippet| {
                        std::mem::size_of::<ChatSearchSnippet>()
                            .saturating_add(snippet.text.capacity())
                            .saturating_add(
                                snippet.marks.capacity() * std::mem::size_of::<Range<usize>>(),
                            )
                    })
                    .sum::<usize>(),
            )
    }
}

pub fn chat_search_needle(query: &str) -> Option<Vec<char>> {
    (!query.is_empty() && query.len() <= MAX_TRANSCRIPT_FIND_BYTES)
        .then(|| query.chars().map(folded).collect())
}

#[cfg(any(test, feature = "test-support"))]
pub fn search_messages(
    identity: &str,
    messages: &[ChatMessage],
    created_unix_ms: u64,
    needle: &[char],
    window: Option<&Range<u64>>,
) -> Option<ChatSearchHit> {
    search_entries(
        identity,
        messages.len(),
        messages
            .iter()
            .enumerate()
            .map(|(ordinal, message)| (ordinal, message, true)),
        created_unix_ms,
        needle,
        window,
    )
}

#[cfg(any(test, feature = "test-support"))]
fn search_entries<'a>(
    identity: &str,
    messages: usize,
    entries: impl Iterator<Item = (usize, &'a ChatMessage, bool)>,
    created_unix_ms: u64,
    needle: &[char],
    window: Option<&Range<u64>>,
) -> Option<ChatSearchHit> {
    let mut builder = HitBuilder::new(identity, messages, created_unix_ms);
    let mut matcher = Matcher::new(needle);
    for (ordinal, message, original) in entries {
        let (count, first) = matcher.matches(&message.text);
        let quote = first
            .clone()
            .filter(|_| builder.wants_snippet(message.at_unix_ms, window))
            .map(|first| excerpt(&message.text, first, needle));
        builder.message(
            ordinal,
            message.speaker,
            message.model,
            message.at_unix_ms,
            count,
            first,
            quote,
            original,
            window,
        );
    }
    builder.finish()
}

pub fn strip_bin(ordinal: usize, messages: usize) -> usize {
    (ordinal.saturating_mul(CHAT_SEARCH_STRIP_BINS) / messages.max(1))
        .min(CHAT_SEARCH_STRIP_BINS - 1)
}

/// Quotes `text` around `first` on one collapsed-whitespace line. Starts slightly before the match
/// at a word boundary so leading context stays intact and narrow UI truncation never clips the
/// match first.
pub fn excerpt(text: &str, first: Range<usize>, needle: &[char]) -> (String, Vec<Range<usize>>) {
    let mut start = text[..first.start]
        .char_indices()
        .rev()
        .nth(EXCERPT_LEAD_CHARACTERS.saturating_sub(1))
        .map_or(0, |(index, _)| index);
    if start > 0 {
        if let Some(space) = text[start..first.start].find(char::is_whitespace) {
            start += space;
        }
    }
    let end = text[start..]
        .char_indices()
        .nth(EXCERPT_CHARACTERS)
        .map_or(text.len(), |(index, _)| start + index)
        .max(first.end);
    let mut line = String::with_capacity(end - start + 8);
    if start > 0 {
        line.push('…');
    }
    let mut wrote = false;
    let mut space = false;
    for character in text[start..end].chars() {
        if character.is_whitespace() || character.is_control() {
            space = wrote;
            continue;
        }
        if space {
            line.push(' ');
            space = false;
        }
        line.push(character);
        wrote = true;
    }
    if end < text.len() {
        line.push('…');
    }
    let mut marks = Vec::new();
    let mut from = 0;
    while let Some(range) = find_folded(&line, from, needle) {
        from = range.end;
        marks.push(range);
    }
    (line, marks)
}

pub struct ChatSearchWorker {
    requests: mpsc::Sender<ChatSearchRequest>,
    events: mpsc::Receiver<ChatSearchEvent>,
}

#[derive(Debug)]
pub enum ChatSearchPoll {
    Event(ChatSearchEvent),
    Empty,
    Gone,
}

impl ChatSearchWorker {
    pub fn start() -> std::io::Result<Self> {
        let (requests, requested) = mpsc::channel();
        let (reporter, events) = mpsc::sync_channel(CHAT_SEARCH_EVENT_CAPACITY);
        thread::Builder::new()
            .name("mutator-chat-search".to_owned())
            .spawn(move || {
                let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    serve_searches(&requested, &reporter, ChatSearchCorpus::default());
                }));
                if let Err(payload) = stopped {
                    let _ = reporter.send(ChatSearchEvent::Stopped {
                        reason: mutator_panic_detail(payload.as_ref()).to_owned(),
                    });
                }
            })?;
        Ok(Self { requests, events })
    }

    /// Hand the worker a search, which replaces any it has not finished.
    /// `false` means the worker is gone.
    pub fn ask(&self, request: ChatSearchRequest) -> bool {
        self.requests.send(request).is_ok()
    }

    pub fn poll(&self) -> ChatSearchPoll {
        match self.events.try_recv() {
            Ok(event) => ChatSearchPoll::Event(event),
            Err(mpsc::TryRecvError::Empty) => ChatSearchPoll::Empty,
            Err(mpsc::TryRecvError::Disconnected) => ChatSearchPoll::Gone,
        }
    }

    pub fn is_ready(&self) -> bool {
        self.events.is_ready()
    }

    /// Wait for the worker's next report until `passed` reports hang-guard
    /// expiry, as a test does to see a search through to its end.
    #[cfg(any(test, feature = "test-support"))]
    pub fn wait_with(&self, passed: impl Fn() -> bool) -> ChatSearchPoll {
        loop {
            match self
                .events
                .recv_timeout(std::time::Duration::from_millis(20))
            {
                Ok(event) => return ChatSearchPoll::Event(event),
                Err(mpsc::RecvTimeoutError::Disconnected) => return ChatSearchPoll::Gone,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    assert!(!passed(), "the chat search worker reported nothing")
                }
            }
        }
    }

    #[cfg(test)]
    pub fn wait(&self) -> ChatSearchPoll {
        let deadline = crate::tests_prelude::test_deadline(std::time::Duration::from_secs(30));
        self.wait_with(|| seeddesk_test_seal::hang_guard::passed(deadline))
    }
}

enum Served {
    Finished,
    Superseded(ChatSearchRequest),
    Closed,
}

fn serve_searches(
    requests: &mpsc::Receiver<ChatSearchRequest>,
    events: &mpsc::SyncSender<ChatSearchEvent>,
    mut corpus: ChatSearchCorpus,
) {
    let mut next = None;
    loop {
        let request = match next.take() {
            Some(request) => request,
            None => match requests.recv() {
                Ok(request) => request,
                Err(_) => return,
            },
        };
        let Some(request) = newest(request, requests) else {
            return;
        };
        match run_search(&mut corpus, request, requests, events) {
            Served::Finished => {}
            Served::Superseded(newer) => next = Some(newer),
            Served::Closed => return,
        }
    }
}

fn newest(
    mut request: ChatSearchRequest,
    requests: &mpsc::Receiver<ChatSearchRequest>,
) -> Option<ChatSearchRequest> {
    loop {
        match requests.try_recv() {
            Ok(newer) => request = newer,
            Err(mpsc::TryRecvError::Empty) => return Some(request),
            Err(mpsc::TryRecvError::Disconnected) => return None,
        }
    }
}

/// Run one search over every chat it names, the most recently written first,
/// reporting as it goes.
fn run_search(
    corpus: &mut ChatSearchCorpus,
    request: ChatSearchRequest,
    requests: &mpsc::Receiver<ChatSearchRequest>,
    events: &mpsc::SyncSender<ChatSearchEvent>,
) -> Served {
    corpus.retain(&request.sources);
    let needle = chat_search_needle(&request.query);
    let total = request.sources.len();
    let mut order = request
        .sources
        .iter()
        .map(|source| {
            let written = fs::symlink_metadata(&source.path)
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
                .unwrap_or_default();
            (written, source)
        })
        .collect::<Vec<_>>();
    order.sort_by_key(|(written, _)| std::cmp::Reverse(*written));
    let mut hits = Vec::new();
    let mut unreadable = 0;
    let left_out = 0;
    for (searched, (_, source)) in order.into_iter().enumerate() {
        match requests.try_recv() {
            Ok(newer) => {
                return match newest(newer, requests) {
                    Some(newer) => Served::Superseded(newer),
                    None => Served::Closed,
                };
            }
            Err(mpsc::TryRecvError::Disconnected) => return Served::Closed,
            Err(mpsc::TryRecvError::Empty) => {}
        }
        let mut interrupted = None;
        let mut current = || {
            if interrupted.is_some() {
                return false;
            }
            match requests.try_recv() {
                Ok(newer) => {
                    interrupted = Some(match newest(newer, requests) {
                        Some(newer) => Served::Superseded(newer),
                        None => Served::Closed,
                    })
                }
                Err(mpsc::TryRecvError::Disconnected) => interrupted = Some(Served::Closed),
                Err(mpsc::TryRecvError::Empty) => {}
            }
            interrupted.is_none()
        };
        let refreshed = corpus.refresh_current(source, &mut current);
        if refreshed != Refreshed::Ready {
            unreadable += 1;
        }
        if let Some(needle) = &needle {
            match corpus.search_current(
                &source.identity,
                needle,
                request.window.as_ref(),
                &mut current,
            ) {
                Ok(hit) => hits.extend(hit),
                Err(_) if refreshed == Refreshed::Ready => unreadable += 1,
                Err(_) => {}
            }
        }
        if let Some(served) = interrupted {
            return served;
        }
        let searched = searched + 1;
        if (hits.len() >= CHAT_SEARCH_HITS_PER_REPORT || searched % CHAT_SEARCH_REPORT_EVERY == 0)
            && events
                .send(ChatSearchEvent::Found {
                    generation: request.generation,
                    searched,
                    total,
                    hits: std::mem::take(&mut hits),
                })
                .is_err()
        {
            return Served::Closed;
        }
    }
    let reported = events
        .send(ChatSearchEvent::Found {
            generation: request.generation,
            searched: total,
            total,
            hits,
        })
        .and_then(|()| {
            events.send(ChatSearchEvent::Finished {
                generation: request.generation,
                total,
                unreadable,
                left_out,
            })
        });
    if reported.is_err() {
        return Served::Closed;
    }
    Served::Finished
}

#[cfg(any(test, feature = "test-support"))]
pub fn search_to_end(
    corpus: &mut ChatSearchCorpus,
    request: ChatSearchRequest,
) -> Vec<ChatSearchEvent> {
    let (_requests, requested) = mpsc::channel();
    let (reporter, events) = mpsc::sync_channel(4_096);
    let served = run_search(corpus, request, &requested, &reporter);
    assert!(matches!(served, Served::Finished));
    drop(reporter);
    events.into_iter().collect()
}
