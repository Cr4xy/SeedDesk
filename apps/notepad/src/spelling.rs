//! Lazy local English spelling review: 1 running + 1 replaceable waiting task (retiring canceled
//! workers before release), no fallback dictionary, no mutation/persistence/network.
//! Checks UTF-8 letter+internal-apostrophe tokens (ASCII/Latin-1/Ext-A/B/Ext-Additional; skips
//! digits/underscores/combining marks whole; 1-to-1 case only, no sharp-s->SS;
//! exact/title/ALL-CAPS); Ignore/Next don't wrap.

use crate::{
    authoring::{Edit, EditPlan},
    document::Version,
};
use seeddesk_app_storage::saved::ReadTask;
use std::{
    borrow::Borrow,
    collections::{BTreeMap, HashSet},
    hash::{Hash, Hasher},
    ops::Range,
    sync::{atomic::AtomicBool, atomic::Ordering, mpsc, Arc},
};

/// Called off the window thread, only for a requested review. The returned
/// string is moved into the index; never build a second per-word string list.
pub type DictionaryProvider = Arc<dyn Fn() -> Result<String, String> + Send + Sync>;

/// An algorithm refusal, for the application to present in its own language.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpellingError {
    InvalidScope,
    Stale,
    NoIssue,
    InvalidReplacement,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DictionaryError {
    Empty,
    /// One-based line number. Leading/trailing whitespace is not silently cut.
    InvalidLine {
        line: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpellingFailure {
    Provider(String),
    Dictionary(DictionaryError),
    Worker(String),
}

#[derive(Clone, Debug)]
pub enum ReviewState {
    Closed,
    Working,
    Issue(Issue),
    Complete,
    Failed(SpellingFailure),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SuggestionState {
    NotRequested,
    Working,
    Ready(Vec<String>),
}

/// Clone this when presenting a selected issue and pass it back with actions.
/// Private identity fields prevent fabricating a token from an old byte range.
#[derive(Clone, Debug)]
pub struct Issue {
    fence: Fence,
    range: Range<usize>,
    text: Arc<str>,
}

impl Issue {
    pub fn word(&self) -> &str {
        &self.text[self.range.clone()]
    }

    pub fn range(&self) -> Range<usize> {
        self.range.clone()
    }

    pub fn version(&self) -> Version {
        self.fence.version
    }

    fn same(&self, other: &Self) -> bool {
        self.fence.same(&other.fence)
            && self.range == other.range
            && Arc::ptr_eq(&self.text, &other.text)
    }
}

/// Pointer identities cannot wrap, or collide with another model's counters.
#[derive(Clone, Debug)]
struct Fence {
    version: Version,
    review: Arc<()>,
    request: Arc<()>,
}

impl Fence {
    fn same(&self, other: &Self) -> bool {
        self.version == other.version
            && Arc::ptr_eq(&self.review, &other.review)
            && Arc::ptr_eq(&self.request, &other.request)
    }
}

struct Review {
    fence: Fence,
    text: Arc<str>,
    scope: Range<usize>,
    cursor: usize,
    ignored: Arc<HashSet<IgnoredWord>>,
    dictionary: Option<Arc<Dictionary>>,
}

pub struct Spelling {
    active: Option<Review>,
    state: ReviewState,
    suggestions: SuggestionState,
    running: Option<Running>,
    waiting: Option<Job>,
}

impl Default for Spelling {
    fn default() -> Self {
        Self {
            active: None,
            state: ReviewState::Closed,
            suggestions: SuggestionState::NotRequested,
            running: None,
            waiting: None,
        }
    }
}

impl Spelling {
    pub fn busy(&self) -> bool {
        self.running.is_some() || self.waiting.is_some()
    }

    /// The caller chooses the scope, even when it deliberately chooses all text.
    /// An empty scope reviews nothing. No dictionary is loaded on the UI thread.
    pub fn begin(
        &mut self,
        version: Version,
        text: Arc<str>,
        scope: Range<usize>,
        provider: DictionaryProvider,
    ) -> Result<(), SpellingError> {
        if !valid_range(&text, &scope) {
            return Err(SpellingError::InvalidScope);
        }
        self.cancel();
        let fence = Fence {
            version,
            review: Arc::new(()),
            request: Arc::new(()),
        };
        let job = Job {
            fence: fence.clone(),
            text: text.clone(),
            scope: scope.clone(),
            action: Work::Begin(provider),
        };
        self.active = Some(Review {
            fence,
            text,
            cursor: scope.start,
            scope,
            ignored: Arc::new(HashSet::new()),
            dictionary: None,
        });
        self.state = ReviewState::Working;
        self.submit(job);
        Ok(())
    }

    /// Invalidates every issue and pending result immediately, without joining.
    /// Keep polling to retire a running task; it never publishes after cancel.
    pub fn cancel(&mut self) {
        self.active = None;
        self.state = ReviewState::Closed;
        self.suggestions = SuggestionState::NotRequested;
        self.waiting = None;
        self.cancel_running();
    }

    pub fn state(&self) -> &ReviewState {
        &self.state
    }

    pub fn suggestions(&self) -> &SuggestionState {
        &self.suggestions
    }

    /// Must cancel on target switch even if the new target happens to have the same Version.
    pub fn poll(&mut self, live_version: Version) -> bool {
        let mut changed = false;
        if self
            .active
            .as_ref()
            .is_some_and(|review| review.fence.version != live_version)
        {
            self.cancel();
            changed = true;
        }
        let ready = self.running.as_mut().and_then(|running| {
            if let Some(task) = &running.task {
                task.poll().map(Some)
            } else {
                match running.finished.try_recv() {
                    Ok(()) | Err(mpsc::TryRecvError::Disconnected) => Some(None),
                    Err(mpsc::TryRecvError::Empty) => None,
                }
            }
        });
        let Some(answer) = ready else {
            return changed;
        };
        let running = self.running.take().expect("completed spelling task");
        if let Some(job) = self.waiting.take() {
            changed |= self.start(job);
        }
        if !self
            .active
            .as_ref()
            .is_some_and(|review| review.fence.same(&running.fence))
        {
            return changed;
        }
        let Some(answer) = answer else {
            return changed;
        };
        let answer = match answer {
            Ok(answer) => answer,
            Err(error) => Answer::Failed(SpellingFailure::Worker(error)),
        };
        self.accept(answer);
        true
    }

    /// Deterministic test barrier using finite injected providers: waits on completion receipts (no
    /// sleeps/spins), applies production poll fences,
    /// and drains coalesced requests. Never call from a production event loop.
    #[cfg(test)]
    pub fn finish_for_test(&mut self, live_version: Version) {
        while let Some(running) = &mut self.running {
            if let Some(task) = running.task.take() {
                running.task = Some(ReadTask::ready(task.finish()));
            } else {
                let _ = running.finished.recv();
                // The sender has ended as well, so poll observes Disconnected
                // after this barrier consumed its completion receipt.
            }
            self.poll(live_version);
        }
    }

    pub fn next(&mut self, live_version: Version, issue: &Issue) -> Result<(), SpellingError> {
        self.advance(live_version, issue, false)
    }

    pub fn ignore(&mut self, live_version: Version, issue: &Issue) -> Result<(), SpellingError> {
        self.advance(live_version, issue, true)
    }

    fn next_job(&mut self, action: impl FnOnce(&Review, Arc<Dictionary>) -> Work) -> Job {
        let review = self.active.as_mut().expect("checked review");
        review.fence.request = Arc::new(());
        let dictionary = review.dictionary.clone().expect("issue has dictionary");
        Job {
            fence: review.fence.clone(),
            text: review.text.clone(),
            scope: review.scope.clone(),
            action: action(review, dictionary),
        }
    }

    fn advance(
        &mut self,
        live_version: Version,
        issue: &Issue,
        ignore: bool,
    ) -> Result<(), SpellingError> {
        self.check_issue(live_version, issue)?;
        if ignore {
            let review = self.active.as_mut().expect("checked review");
            Arc::make_mut(&mut review.ignored).insert(IgnoredWord {
                text: issue.text.clone(),
                range: issue.range.clone(),
            });
        }
        let job = self.next_job(|review, dictionary| Work::Scan {
            dictionary,
            cursor: review.cursor,
            ignored: review.ignored.clone(),
        });
        self.state = ReviewState::Working;
        self.suggestions = SuggestionState::NotRequested;
        self.submit(job);
        Ok(())
    }

    /// Only the current selected issue can request a candidate search. Repeated
    /// requests for that issue reuse the pending or ready result.
    pub fn request_suggestions(
        &mut self,
        live_version: Version,
        issue: &Issue,
    ) -> Result<(), SpellingError> {
        self.check_issue(live_version, issue)?;
        if !matches!(self.suggestions, SuggestionState::NotRequested) {
            return Ok(());
        }
        let job = self.next_job(|_, dictionary| Work::Suggest {
            dictionary,
            issue: issue.clone(),
        });
        self.suggestions = SuggestionState::Working;
        self.submit(job);
        Ok(())
    }

    /// Produces one checked edit for a grouped Undo transaction and closes the review; caller must
    /// recheck live target/version first.
    /// Typed replacements skip suggestion fetch but must be one supported word and change original
    /// bytes.
    pub fn correction(
        &mut self,
        live_version: Version,
        live_text: &str,
        issue: &Issue,
        replacement: &str,
    ) -> Result<EditPlan, SpellingError> {
        self.check_issue(live_version, issue)?;
        let review = self.active.as_ref().expect("checked review");
        if live_text.get(issue.range.clone()) != Some(issue.word())
            || review.text.get(issue.range.clone()) != Some(issue.word())
            || !valid_range(live_text, &review.scope)
        {
            self.cancel();
            return Err(SpellingError::Stale);
        }
        if !supported_word(replacement)
            || token_end(replacement, 0, replacement.len(), &AtomicBool::new(false))
                != Some(replacement.len())
            || replacement == issue.word()
        {
            return Err(SpellingError::InvalidReplacement);
        }
        let plan = EditPlan {
            scope: review.scope.clone(),
            affected: 1,
            edits: vec![Edit {
                range: issue.range.clone(),
                replacement: replacement.to_owned(),
            }],
        };
        self.cancel();
        Ok(plan)
    }

    fn check_issue(&mut self, live_version: Version, issue: &Issue) -> Result<(), SpellingError> {
        let Some(review) = &self.active else {
            return Err(SpellingError::Stale);
        };
        if review.fence.version != live_version {
            self.cancel();
            return Err(SpellingError::Stale);
        }
        if issue.version() != live_version {
            return Err(SpellingError::Stale);
        }
        match &self.state {
            ReviewState::Issue(current) if current.same(issue) => Ok(()),
            ReviewState::Issue(_) => Err(SpellingError::Stale),
            _ => Err(SpellingError::NoIssue),
        }
    }

    fn submit(&mut self, job: Job) {
        if self.running.is_some() {
            self.cancel_running();
            self.waiting = Some(job);
        } else {
            self.start(job);
        }
    }

    fn start(&mut self, job: Job) -> bool {
        let fence = job.fence.clone();
        let (send, finished) = mpsc::channel();
        let completion = Completion(send);
        #[cfg(not(test))]
        let task = ReadTask::start_cancellable_named("checking spelling", move |cancel| {
            let _completion = completion;
            Ok(job.execute(cancel))
        });
        // Ready tasks make completion order an explicit test input. No test
        // relies on a scheduler, sleep, elapsed time or a real dictionary.
        #[cfg(test)]
        let task: Result<_, String> = {
            let _completion = completion;
            Ok(ReadTask::ready(Ok(job.execute(&AtomicBool::new(false)))))
        };
        match task {
            Ok(task) => {
                self.running = Some(Running {
                    fence,
                    task: Some(task),
                    finished,
                });
                false
            }
            Err(error) => {
                self.accept(Answer::Failed(SpellingFailure::Worker(error)));
                true
            }
        }
    }

    fn cancel_running(&mut self) {
        if let Some(running) = &mut self.running {
            if let Some(task) = running.task.take() {
                task.cancel();
                // Dropping the receiver frees memory immediately; the receipt keeps the slot busy
                // until the worker retires.
            }
        }
    }

    fn accept(&mut self, answer: Answer) {
        let Some(review) = &mut self.active else {
            return;
        };
        match answer {
            Answer::Found { dictionary, range } => {
                review.dictionary = Some(dictionary);
                self.state = match range {
                    Some(range) => {
                        review.cursor = range.end;
                        ReviewState::Issue(Issue {
                            fence: review.fence.clone(),
                            range,
                            text: review.text.clone(),
                        })
                    }
                    None => ReviewState::Complete,
                };
                self.suggestions = SuggestionState::NotRequested;
            }
            Answer::Suggestions(words) => self.suggestions = SuggestionState::Ready(words),
            Answer::Failed(failure) => {
                review.dictionary = None;
                self.suggestions = SuggestionState::NotRequested;
                self.state = ReviewState::Failed(failure);
            }
            Answer::Canceled => {}
        }
    }
}

fn valid_range(text: &str, range: &Range<usize>) -> bool {
    range.start <= range.end
        && range.end <= text.len()
        && text.is_char_boundary(range.start)
        && text.is_char_boundary(range.end)
}

struct Running {
    fence: Fence,
    task: Option<ReadTask<Answer>>,
    finished: mpsc::Receiver<()>,
}

struct Completion(mpsc::Sender<()>);

impl Drop for Completion {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

struct Job {
    fence: Fence,
    text: Arc<str>,
    scope: Range<usize>,
    action: Work,
}

enum Work {
    Begin(DictionaryProvider),
    Scan {
        dictionary: Arc<Dictionary>,
        cursor: usize,
        ignored: Arc<HashSet<IgnoredWord>>,
    },
    Suggest {
        dictionary: Arc<Dictionary>,
        issue: Issue,
    },
}

enum Answer {
    Found {
        dictionary: Arc<Dictionary>,
        range: Option<Range<usize>>,
    },
    Suggestions(Vec<String>),
    Failed(SpellingFailure),
    Canceled,
}

/// Ignore stores snapshot slices too: even a single document-sized token is
/// never copied into a transient personal dictionary.
#[derive(Clone)]
struct IgnoredWord {
    text: Arc<str>,
    range: Range<usize>,
}

impl Borrow<str> for IgnoredWord {
    fn borrow(&self) -> &str {
        &self.text[self.range.clone()]
    }
}

impl PartialEq for IgnoredWord {
    fn eq(&self, other: &Self) -> bool {
        Borrow::<str>::borrow(self) == Borrow::<str>::borrow(other)
    }
}

impl Eq for IgnoredWord {}

impl Hash for IgnoredWord {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Borrow::<str>::borrow(self).hash(state);
    }
}

impl Job {
    fn execute(self, cancel: &AtomicBool) -> Answer {
        if cancel.load(Ordering::Relaxed) {
            return Answer::Canceled;
        }
        let (dictionary, cursor, ignored) = match self.action {
            Work::Begin(provider) => {
                let blob = match provider() {
                    Ok(blob) => blob,
                    Err(error) => return Answer::Failed(SpellingFailure::Provider(error)),
                };
                let dictionary = match Dictionary::parse(blob, cancel) {
                    Ok(Some(dictionary)) => Arc::new(dictionary),
                    Ok(None) => return Answer::Canceled,
                    Err(error) => return Answer::Failed(SpellingFailure::Dictionary(error)),
                };
                (dictionary, self.scope.start, Arc::new(HashSet::new()))
            }
            Work::Scan {
                dictionary,
                cursor,
                ignored,
            } => (dictionary, cursor, ignored),
            Work::Suggest { dictionary, issue } => {
                return match dictionary.suggest(issue.word(), cancel) {
                    Some(words) => Answer::Suggestions(words),
                    None => Answer::Canceled,
                };
            }
        };
        let Some(range) = find_next(
            &self.text,
            self.scope,
            cursor,
            &dictionary,
            &ignored,
            cancel,
        ) else {
            return Answer::Canceled;
        };
        Answer::Found { dictionary, range }
    }
}

/// Single owned UTF-8 blob, per-unique-entry offsets (starts reserves nonempty input lines so
/// duplicates leave spare capacity), and scalar-length buckets.
/// Logical payload blob.len() + starts.len()*size_of::<usize>() +
/// buckets.len()*3*size_of::<usize>() excludes BTree/allocator/spare-capacity overhead and process
/// RSS.
struct Dictionary {
    blob: String,
    starts: Vec<usize>,
    buckets: BTreeMap<usize, Range<usize>>,
}

impl Dictionary {
    fn parse(blob: String, cancel: &AtomicBool) -> Result<Option<Self>, DictionaryError> {
        let count = blob.lines().filter(|line| !line.is_empty()).count();
        let mut starts = Vec::with_capacity(count);
        let mut offset = 0;
        for (line, record) in blob.split_inclusive('\n').enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let word = record.strip_suffix('\n').unwrap_or(record);
            let word = word.strip_suffix('\r').unwrap_or(word);
            if !word.is_empty() {
                if word.chars().any(|c| c.is_whitespace() || c.is_control()) {
                    return Err(DictionaryError::InvalidLine { line: line + 1 });
                }
                starts.push(offset);
            }
            offset += record.len();
        }
        if starts.is_empty() {
            return Err(DictionaryError::Empty);
        }
        // No word is copied during sorting or lookup. The index ordering is
        // scalar length first, then exact UTF8 bytes, independent of locale.
        starts.sort_unstable_by(|a, b| {
            let a = word_at(&blob, *a);
            let b = word_at(&blob, *b);
            a.chars().count().cmp(&b.chars().count()).then(a.cmp(b))
        });
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        starts.dedup_by(|a, b| word_at(&blob, *a) == word_at(&blob, *b));
        let mut buckets = BTreeMap::new();
        for (index, start) in starts.iter().enumerate() {
            let length = word_at(&blob, *start).chars().count();
            buckets
                .entry(length)
                .and_modify(|range: &mut Range<usize>| range.end = index + 1)
                .or_insert(index..index + 1);
        }
        Ok(Some(Self {
            blob,
            starts,
            buckets,
        }))
    }

    fn exact(&self, word: &str) -> bool {
        self.buckets
            .get(&word.chars().count())
            .is_some_and(|bucket| {
                self.starts[bucket.clone()]
                    .binary_search_by(|start| word_at(&self.blob, *start).cmp(word))
                    .is_ok()
            })
    }

    fn knows(&self, word: &str) -> bool {
        if self.exact(word) {
            return true;
        }
        match case_of(word) {
            Case::Title => self.exact_case(word, Case::Lower),
            Case::Upper => self.exact_case(word, Case::Lower) || self.exact_case(word, Case::Title),
            _ => false,
        }
    }

    fn exact_case(&self, word: &str, case: Case) -> bool {
        self.buckets
            .get(&word.chars().count())
            .is_some_and(|bucket| {
                self.starts[bucket.clone()]
                    .binary_search_by(|start| {
                        word_at(&self.blob, *start)
                            .chars()
                            .cmp(word.chars().enumerate().map(|(i, c)| case_char(c, i, case)))
                    })
                    .is_ok()
            })
    }

    fn suggest(&self, word: &str, cancel: &AtomicBool) -> Option<Vec<String>> {
        const RETURNED: usize = 8;
        let length = word.chars().count();
        let lengths = length.saturating_sub(2)..=length.saturating_add(2);
        if self.buckets.range(lengths.clone()).next().is_none() {
            return if cancel.load(Ordering::Relaxed) {
                None
            } else {
                Some(Vec::new())
            };
        }
        let query: Vec<char> = word.chars().collect();
        let style = case_of(word);
        let mut best = Vec::<(u8, String)>::new();
        for (_, bucket) in self.buckets.range(lengths) {
            for start in &self.starts[bucket.clone()] {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let candidate = word_at(&self.blob, *start);
                let output_case = match (style, case_of(candidate)) {
                    (Case::Upper, Case::Lower | Case::Title) => Case::Upper,
                    (Case::Title, Case::Lower) => Case::Title,
                    _ => Case::Exact,
                };
                let chars = candidate
                    .chars()
                    .enumerate()
                    .map(|(index, c)| case_char(c, index, output_case));
                let Some(distance) = distance_two(&query, chars, cancel)? else {
                    continue;
                };
                if distance == 0 {
                    continue;
                }
                let output = recase(candidate, output_case);
                if !supported_word(&output) || best.iter().any(|(_, old)| old == &output) {
                    continue;
                }
                best.push((distance, output));
                best.sort_unstable();
                best.truncate(RETURNED);
            }
        }
        Some(best.into_iter().map(|(_, word)| word).collect())
    }
}

fn word_at(blob: &str, start: usize) -> &str {
    let tail = &blob[start..];
    let word = tail.split_once('\n').map_or(tail, |(word, _)| word);
    word.strip_suffix('\r').unwrap_or(word)
}

#[derive(Clone, Copy)]
enum Case {
    Exact,
    Lower,
    Title,
    Upper,
}

fn case_of(word: &str) -> Case {
    let mut letters = word.chars().filter(|c| english_letter(*c));
    let Some(first) = letters.next() else {
        return Case::Exact;
    };
    if first.is_uppercase() {
        let mut lower = true;
        let mut upper = true;
        for c in letters {
            lower &= c.is_lowercase();
            upper &= c.is_uppercase();
        }
        if upper {
            Case::Upper
        } else if lower {
            Case::Title
        } else {
            Case::Exact
        }
    } else if first.is_lowercase() && letters.all(char::is_lowercase) {
        Case::Lower
    } else {
        Case::Exact
    }
}

fn one_case(c: char, upper: bool) -> char {
    if !english_letter(c) {
        return c;
    }
    if upper {
        let mut mapped = c.to_uppercase();
        let first = mapped.next().unwrap_or(c);
        if mapped.next().is_none() {
            first
        } else {
            c
        }
    } else {
        let mut mapped = c.to_lowercase();
        let first = mapped.next().unwrap_or(c);
        if mapped.next().is_none() {
            first
        } else {
            c
        }
    }
}

fn case_char(c: char, index: usize, case: Case) -> char {
    match case {
        Case::Exact => c,
        Case::Lower => one_case(c, false),
        Case::Title => one_case(c, index == 0),
        Case::Upper => one_case(c, true),
    }
}

fn recase(word: &str, case: Case) -> String {
    word.chars()
        .enumerate()
        .map(|(index, c)| case_char(c, index, case))
        .collect()
}

fn english_letter(c: char) -> bool {
    c.is_ascii_alphabetic()
        || (matches!(c as u32, 0x00c0..=0x024f | 0x1e00..=0x1eff) && c.is_alphabetic())
}

fn apostrophe(c: char) -> bool {
    matches!(c, '\'' | '\u{2019}')
}

fn token_body(c: char) -> bool {
    c.is_alphanumeric()
        || c == '_'
        || matches!(c as u32, 0x0300..=0x036f | 0x1ab0..=0x1aff | 0x1dc0..=0x1dff
            | 0x20d0..=0x20ff | 0xfe20..=0xfe2f | 0x200c..=0x200d | 0xfe0f)
}

fn supported_word(word: &str) -> bool {
    if !word.chars().next().is_some_and(english_letter)
        || !word.chars().next_back().is_some_and(english_letter)
    {
        return false;
    }
    let mut chars = word.chars().peekable();
    let mut previous = None::<char>;
    while let Some(c) = chars.next() {
        if !english_letter(c)
            && !(apostrophe(c)
                && previous.is_some_and(english_letter)
                && chars.peek().is_some_and(|next| english_letter(*next)))
        {
            return false;
        }
        previous = Some(c);
    }
    true
}

/// Whether a scope boundary falls inside a whole token, including apostrophes.
fn continues_at(text: &str, at: usize) -> bool {
    let mut left = text[..at].chars().rev();
    let mut right = text[at..].chars();
    let (Some(a), Some(b)) = (left.next(), right.next()) else {
        return false;
    };
    (token_body(a) && token_body(b))
        || (apostrophe(a) && b.is_alphabetic() && left.next().is_some_and(char::is_alphabetic))
        || (apostrophe(b) && a.is_alphabetic() && right.next().is_some_and(char::is_alphabetic))
}

fn token_end(text: &str, start: usize, limit: usize, cancel: &AtomicBool) -> Option<usize> {
    let mut chars = text[start..limit].char_indices().peekable();
    let mut previous = None::<char>;
    let mut end = start;
    while let Some((offset, c)) = chars.next() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let internal = apostrophe(c)
            && previous.is_some_and(char::is_alphabetic)
            && chars.peek().is_some_and(|(_, next)| next.is_alphabetic());
        if !token_body(c) && !internal {
            break;
        }
        previous = Some(c);
        end = start + offset + c.len_utf8();
    }
    Some(end)
}

/// Outer Option denotes cancellation; inner Option denotes end of the scope.
fn find_next(
    text: &str,
    scope: Range<usize>,
    mut cursor: usize,
    dictionary: &Dictionary,
    ignored: &HashSet<IgnoredWord>,
    cancel: &AtomicBool,
) -> Option<Option<Range<usize>>> {
    while cursor < scope.end {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let c = text[cursor..].chars().next()?;
        if !token_body(c) {
            cursor += c.len_utf8();
            continue;
        }
        let end = token_end(text, cursor, scope.end, cancel)?;
        let range = cursor..end;
        cursor = end;
        let word = &text[range.clone()];
        if !continues_at(text, range.start)
            && !continues_at(text, range.end)
            && supported_word(word)
            && !ignored.contains(word)
            && !dictionary.knows(word)
        {
            return Some(Some(range));
        }
    }
    Some(None)
}

/// Banded scalar Levenshtein (max distance 2). Outer None is cancellation; Some(None) is distance >
/// 2.
fn distance_two(
    query: &[char],
    candidate: impl Iterator<Item = char>,
    cancel: &AtomicBool,
) -> Option<Option<u8>> {
    let mut previous = [3_u8; 5];
    let mut low = 0;
    let mut high = query.len().min(2);
    for (j, value) in previous.iter_mut().enumerate().take(high + 1) {
        *value = j as u8;
    }
    for (index, c) in candidate.enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let row = index + 1;
        let next_low = row.saturating_sub(2);
        let next_high = query.len().min(row.saturating_add(2));
        if next_low > next_high {
            return Some(None);
        }
        let get_previous = |j: usize| {
            if j >= low && j <= high {
                previous[j - low]
            } else {
                3
            }
        };
        let mut current = [3_u8; 5];
        for j in next_low..=next_high {
            current[j - next_low] = if j == 0 {
                row.min(3) as u8
            } else {
                let insertion = if j > next_low {
                    current[j - 1 - next_low]
                } else {
                    3
                };
                (get_previous(j) + 1)
                    .min(insertion + 1)
                    .min(get_previous(j - 1) + u8::from(query[j - 1] != c))
                    .min(3)
            };
        }
        if current.iter().all(|value| *value > 2) {
            return Some(None);
        }
        previous = current;
        low = next_low;
        high = next_high;
    }
    Some(
        if query.len() >= low && query.len() <= high && previous[query.len() - low] <= 2 {
            Some(previous[query.len() - low])
        } else {
            None
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    const VERSION: Version = Version {
        document: 41,
        revision: 7,
    };

    fn dictionary(words: &str) -> Arc<Dictionary> {
        Arc::new(
            Dictionary::parse(words.to_owned(), &AtomicBool::new(false))
                .unwrap()
                .unwrap(),
        )
    }

    fn provider(words: &str) -> DictionaryProvider {
        let words = words.to_owned();
        Arc::new(move || Ok(words.clone()))
    }

    fn issue(model: &Spelling) -> Issue {
        let ReviewState::Issue(issue) = model.state() else {
            panic!("expected selected issue, got {:?}", model.state());
        };
        issue.clone()
    }

    fn review(text: &str, scope: Range<usize>, words: &str) -> Spelling {
        let mut model = Spelling::default();
        model
            .begin(VERSION, Arc::from(text), scope, provider(words))
            .unwrap();
        assert!(model.poll(VERSION));
        model
    }

    #[test]
    fn dictionary_keeps_exact_utf8_blob_offsets_and_length_buckets() {
        let blob = "cat\r\n\ncafé\ncan't\ncat\ncan’t\nCafe\u{301}\n";
        let dictionary = dictionary(blob);
        assert_eq!(dictionary.blob, blob);
        assert_eq!(dictionary.starts.len(), 5);
        assert!(dictionary.starts.capacity() >= 6);
        let entries: Vec<_> = dictionary
            .starts
            .iter()
            .map(|at| word_at(blob, *at))
            .collect();
        assert_eq!(entries, ["cat", "café", "Cafe\u{301}", "can't", "can’t"]);
        assert_eq!(dictionary.buckets[&3], 0..1);
        assert_eq!(dictionary.buckets[&4], 1..2);
        assert_eq!(dictionary.buckets[&5], 2..5);
        for word in entries {
            assert!(dictionary.exact(word));
        }
        assert!(!dictionary.exact("cafe"));
        assert!(!dictionary.exact("Café"));
        assert!(Dictionary::parse("\n\r\n".into(), &AtomicBool::new(false))
            .is_err_and(|error| error == DictionaryError::Empty));
        for bad in ["cat\n dog", "cat\nword word", "cat\nwo\0rd"] {
            assert!(Dictionary::parse(bad.into(), &AtomicBool::new(false))
                .is_err_and(|error| error == DictionaryError::InvalidLine { line: 2 }));
        }
        assert!(Dictionary::parse("cat".into(), &AtomicBool::new(true))
            .unwrap()
            .is_none());
    }

    #[test]
    fn english_case_is_exact_then_lower_title_or_all_capitals_without_normalization() {
        let dictionary = dictionary("cat\ncafé\nLondon\niPhone\nNASA\nstraße\ncan't\n");
        for word in [
            "cat", "Cat", "CAT", "café", "Café", "CAFÉ", "London", "LONDON", "iPhone", "NASA",
            "straße", "can't", "Can't", "CAN'T",
        ] {
            assert!(dictionary.knows(word), "{word}");
        }
        for word in [
            "cAt",
            "london",
            "iphone",
            "Iphone",
            "IPHONE",
            "Nasa",
            "nasa",
            "STRASSE",
            "cafe",
            "Cafe\u{301}",
            "can’t",
        ] {
            assert!(!dictionary.knows(word), "{word}");
        }
    }

    #[test]
    fn tokens_keep_byte_offsets_apostrophes_and_skip_unsupported_runs_whole() {
        let text = "猫 abc猫 abc123 a_b cafe\u{301} 'can't' can’t-known café ☃ mispell";
        let mut model = review(text, 0..text.len(), "can't\nknown\ncafé\n");
        let selected = issue(&model);
        assert_eq!(selected.word(), "can’t");
        let at = text.find("can’t").unwrap();
        assert_eq!(selected.range(), at..at + "can’t".len());
        model.next(VERSION, &selected).unwrap();
        assert!(model.poll(VERSION));
        let selected = issue(&model);
        assert_eq!(selected.word(), "mispell");
        assert_eq!(&text[selected.range()], selected.word());
        model.next(VERSION, &selected).unwrap();
        assert!(model.poll(VERSION));
        assert!(matches!(model.state(), ReviewState::Complete));
    }

    #[test]
    fn explicit_scope_includes_only_whole_tokens_and_empty_never_means_document() {
        let text = "bad café wrng can't tail";
        let at = text.find("wrng").unwrap();
        let model = review(text, at..at + 4, "cat\n");
        assert_eq!(issue(&model).range(), at..at + 4);
        for range in [0..0, 1..3, at..at + 3, at + 1..at + 4, 17..20] {
            let model = review(text, range, "cat\n");
            assert!(matches!(model.state(), ReviewState::Complete));
        }
        let mut model = Spelling::default();
        for range in [8..9, 0..text.len() + 1, text.len()..0] {
            assert_eq!(
                model.begin(VERSION, Arc::from(text), range, provider("cat")),
                Err(SpellingError::InvalidScope)
            );
            assert!(model.running.is_none());
        }
    }

    #[test]
    fn next_skips_one_occurrence_ignore_skips_exact_bytes_only_in_this_review() {
        let mut model = review("wrng wrng Wrng wrng", 0..19, "cat");
        let first = issue(&model);
        model.next(VERSION, &first).unwrap();
        assert!(model.poll(VERSION));
        let second = issue(&model);
        assert_eq!(second.range(), 5..9);
        assert_eq!(model.next(VERSION, &first), Err(SpellingError::Stale));
        model.ignore(VERSION, &second).unwrap();
        assert!(model.poll(VERSION));
        let third = issue(&model);
        assert_eq!(third.word(), "Wrng");
        model.next(VERSION, &third).unwrap();
        assert!(model.poll(VERSION));
        assert!(matches!(model.state(), ReviewState::Complete));
        model
            .begin(VERSION, Arc::from("wrng"), 0..4, provider("cat"))
            .unwrap();
        assert!(model.poll(VERSION));
        assert_eq!(issue(&model).word(), "wrng");
    }

    #[test]
    fn suggestions_run_only_for_the_current_issue_and_sort_by_distance_then_bytes() {
        let mut model = review(
            "cot wrng",
            0..8,
            "cat\ncut\ncoat\ncost\ncaught\ncafé\ncats\n",
        );
        assert!(matches!(model.suggestions(), SuggestionState::NotRequested));
        assert!(model.running.is_none());
        let selected = issue(&model);
        model.request_suggestions(VERSION, &selected).unwrap();
        let request = model.active.as_ref().unwrap().fence.request.clone();
        model.request_suggestions(VERSION, &selected).unwrap();
        assert!(Arc::ptr_eq(
            &request,
            &model.active.as_ref().unwrap().fence.request
        ));
        assert!(matches!(model.suggestions(), SuggestionState::Working));
        assert!(model.poll(VERSION));
        assert_eq!(
            model.suggestions(),
            &SuggestionState::Ready(vec![
                "cat".into(),
                "coat".into(),
                "cost".into(),
                "cut".into(),
                "cats".into()
            ])
        );
        assert_eq!(issue(&model).range(), selected.range());
        model.next(VERSION, &selected).unwrap();
        assert_eq!(
            model.request_suggestions(VERSION, &selected),
            Err(SpellingError::NoIssue)
        );
        assert!(model.poll(VERSION));
        assert_eq!(
            model.request_suggestions(VERSION, &selected),
            Err(SpellingError::Stale)
        );
        assert!(matches!(model.suggestions(), SuggestionState::NotRequested));
    }

    #[test]
    fn candidates_are_bounded_case_preserving_and_always_within_two_scalar_edits() {
        let dictionary = dictionary(
            "aaa\naab\naac\naad\naae\naaf\naag\naah\naai\naaj\ncat\ncafé\nLondon\ncan't\n",
        );
        let stop = AtomicBool::new(false);
        let words = dictionary.suggest("aaz", &stop).unwrap();
        assert_eq!(
            words,
            ["aaa", "aab", "aac", "aad", "aae", "aaf", "aag", "aah"]
        );
        assert_eq!(dictionary.suggest("COT", &stop).unwrap(), ["CAT"]);
        assert_eq!(dictionary.suggest("LONDO", &stop).unwrap(), ["LONDON"]);
        assert!(dictionary
            .suggest("cafe", &stop)
            .unwrap()
            .contains(&"café".into()));
        assert_eq!(dictionary.suggest("anything", &AtomicBool::new(true)), None);
    }

    #[test]
    fn correction_returns_one_checked_edit_then_invalidates_every_token() {
        let text = "é cot tail";
        let mut model = review(text, 3..6, "é\ncat\ntail");
        let selected = issue(&model);
        for replacement in ["", "cot", "cat dog", "cat\n", "cat''s", "123", "猫"] {
            assert_eq!(
                model.correction(VERSION, text, &selected, replacement),
                Err(SpellingError::InvalidReplacement)
            );
        }
        let plan = model.correction(VERSION, text, &selected, "cat").unwrap();
        assert_eq!(plan.scope, 3..6);
        assert_eq!(plan.affected, 1);
        assert_eq!(
            plan.edits,
            [Edit {
                range: 3..6,
                replacement: "cat".into()
            }]
        );
        assert!(matches!(model.state(), ReviewState::Closed));
        assert_eq!(
            model.correction(VERSION, text, &selected, "cat"),
            Err(SpellingError::Stale)
        );
        assert!(model.active.is_none());
    }

    #[test]
    fn correction_checks_original_bytes_full_version_and_canceled_review_identity() {
        let mut model = review("cot", 0..3, "cat");
        let old = issue(&model);
        assert_eq!(
            model.correction(VERSION, "cut", &old, "cat"),
            Err(SpellingError::Stale)
        );
        model
            .begin(VERSION, Arc::from("cot"), 0..3, provider("cat"))
            .unwrap();
        assert!(model.poll(VERSION));
        assert_eq!(
            model.correction(VERSION, "cot", &old, "cat"),
            Err(SpellingError::Stale)
        );
        assert!(matches!(model.state(), ReviewState::Issue(_)));
        let current = issue(&model);
        model.cancel();
        assert_eq!(model.ignore(VERSION, &current), Err(SpellingError::Stale));
        for version in [
            Version {
                document: 42,
                ..VERSION
            },
            Version {
                revision: 8,
                ..VERSION
            },
        ] {
            let mut model = review("cot", 0..3, "cat");
            let selected = issue(&model);
            assert_eq!(
                model.correction(version, "cot", &selected, "cat"),
                Err(SpellingError::Stale)
            );
            assert!(matches!(model.state(), ReviewState::Closed));
        }
    }

    #[test]
    fn old_document_actions_do_not_close_a_newer_unrelated_review() {
        let mut model = review("cot", 0..3, "cat");
        let old = issue(&model);
        let version = Version {
            document: 100,
            ..VERSION
        };
        model
            .begin(version, Arc::from("wrng"), 0..4, provider("cat"))
            .unwrap();
        assert!(model.poll(version));
        assert_eq!(
            model.correction(version, "wrng", &old, "cat"),
            Err(SpellingError::Stale)
        );
        assert_eq!(issue(&model).word(), "wrng");
    }

    #[test]
    fn worker_keeps_one_running_and_only_the_latest_waiting_review() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted: DictionaryProvider = {
            let calls = calls.clone();
            Arc::new(move || {
                calls.fetch_add(1, Ordering::Relaxed);
                Ok("cat".into())
            })
        };
        let mut model = Spelling::default();
        model
            .begin(VERSION, Arc::from("older"), 0..5, counted.clone())
            .unwrap();
        // The ready reply is deliberately left in the running slot while the
        // next two requests arrive. Only the last waiting provider may execute.
        model
            .begin(VERSION, Arc::from("middle"), 0..6, counted.clone())
            .unwrap();
        model
            .begin(VERSION, Arc::from("latest"), 0..6, counted)
            .unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(model.running.is_some());
        assert!(model.waiting.is_some());
        assert!(!model.poll(VERSION));
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert!(matches!(model.state(), ReviewState::Working));
        assert!(model.waiting.is_none());
        assert!(model.poll(VERSION));
        assert_eq!(issue(&model).word(), "latest");
    }

    #[test]
    fn canceled_task_holds_its_slot_until_an_explicit_completion_receipt() {
        let mut model = review("cot", 0..3, "cat");
        let selected = issue(&model);
        model.request_suggestions(VERSION, &selected).unwrap();
        let (complete, finished) = mpsc::channel();
        model.running.as_mut().unwrap().finished = finished;
        model.cancel();
        let calls = Arc::new(AtomicUsize::new(0));
        let counted: DictionaryProvider = {
            let calls = calls.clone();
            Arc::new(move || {
                calls.fetch_add(1, Ordering::Relaxed);
                Ok("cat".into())
            })
        };
        model
            .begin(VERSION, Arc::from("later"), 0..5, counted)
            .unwrap();
        assert!(!model.poll(VERSION));
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        complete.send(()).unwrap();
        drop(complete);
        model.finish_for_test(VERSION);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(issue(&model).word(), "later");
        assert!(model.running.is_none());
        assert!(model.waiting.is_none());
    }

    #[test]
    fn cancel_frees_ready_dictionary_and_shared_snapshot_without_another_poll() {
        let snapshot: Arc<str> = Arc::from("cot");
        let weak_text = Arc::downgrade(&snapshot);
        let mut model = Spelling::default();
        model
            .begin(VERSION, snapshot, 0..3, provider("cat"))
            .unwrap();
        let loaded = dictionary("cat");
        let weak_dictionary = Arc::downgrade(&loaded);
        model.running.as_mut().unwrap().task = Some(ReadTask::ready(Ok(Answer::Found {
            dictionary: loaded,
            range: Some(0..3),
        })));
        assert!(weak_dictionary.upgrade().is_some());
        model.cancel();
        assert!(weak_dictionary.upgrade().is_none());
        assert!(weak_text.upgrade().is_none());
        assert!(model.active.is_none());
        assert!(model.waiting.is_none());
        assert!(model.running.as_ref().unwrap().task.is_none());
        assert!(!model.poll(VERSION));
        assert!(matches!(model.state(), ReviewState::Closed));
    }

    #[test]
    fn issues_share_one_snapshot_and_long_tokens_have_no_document_cutoff() {
        let text = "x".repeat(4096);
        let mut model = review(&text, 0..text.len(), "cat");
        let selected = issue(&model);
        assert!(Arc::ptr_eq(
            &selected.text,
            &model.active.as_ref().unwrap().text
        ));
        assert!(Arc::ptr_eq(&selected.text, &selected.clone().text));
        assert_eq!(selected.range(), 0..text.len());
        model.request_suggestions(VERSION, &selected).unwrap();
        model.finish_for_test(VERSION);
        assert_eq!(model.suggestions(), &SuggestionState::Ready(Vec::new()));
    }

    #[test]
    fn late_suggestion_error_or_success_cannot_publish_after_next_cancel_or_new_version() {
        let mut model = review("cot wrng", 0..8, "cat");
        let selected = issue(&model);
        model.request_suggestions(VERSION, &selected).unwrap();
        model.next(VERSION, &selected).unwrap();
        assert!(!model.poll(VERSION));
        assert!(model.poll(VERSION));
        assert_eq!(issue(&model).word(), "wrng");
        assert!(matches!(model.suggestions(), SuggestionState::NotRequested));
        let selected = issue(&model);
        model.request_suggestions(VERSION, &selected).unwrap();
        // Inject an already-failed receiver: failure order is explicit too.
        model.running.as_mut().unwrap().task =
            Some(ReadTask::ready(Err("late worker error".into())));
        model.cancel();
        assert!(!model.poll(VERSION));
        assert!(matches!(model.state(), ReviewState::Closed));
        model
            .begin(VERSION, Arc::from("cot"), 0..3, provider("cat"))
            .unwrap();
        assert!(model.poll(Version {
            document: 99,
            ..VERSION
        }));
        assert!(matches!(model.state(), ReviewState::Closed));
        assert!(model.running.is_none());
    }

    #[test]
    fn idle_and_canceled_waiting_work_never_load_a_dictionary_and_failures_are_explicit() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted: DictionaryProvider = {
            let calls = calls.clone();
            Arc::new(move || {
                calls.fetch_add(1, Ordering::Relaxed);
                Ok("cat".into())
            })
        };
        let mut model = Spelling::default();
        assert!(!model.poll(VERSION));
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        model
            .begin(VERSION, Arc::from("cot"), 0..3, counted.clone())
            .unwrap();
        model
            .begin(VERSION, Arc::from("cot"), 0..3, counted)
            .unwrap();
        model.cancel();
        assert!(!model.poll(VERSION));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(model.running.is_none());
        assert!(model.waiting.is_none());
        let failing: DictionaryProvider = Arc::new(|| Err("opaque provider detail".into()));
        model
            .begin(VERSION, Arc::from("draft"), 0..5, failing)
            .unwrap();
        assert!(model.poll(VERSION));
        assert!(
            matches!(model.state(), ReviewState::Failed(SpellingFailure::Provider(error)) if error == "opaque provider detail")
        );
        assert_eq!(&*model.active.as_ref().unwrap().text, "draft");
        assert!(model.active.as_ref().unwrap().dictionary.is_none());
        model
            .begin(VERSION, Arc::from("draft"), 0..5, provider(""))
            .unwrap();
        assert!(model.poll(VERSION));
        assert!(matches!(
            model.state(),
            ReviewState::Failed(SpellingFailure::Dictionary(DictionaryError::Empty))
        ));
        model
            .begin(VERSION, Arc::from("draft"), 0..5, provider("cat"))
            .unwrap();
        model.running.as_mut().unwrap().task =
            Some(ReadTask::ready(Err("opaque worker detail".into())));
        model.finish_for_test(VERSION);
        assert!(
            matches!(model.state(), ReviewState::Failed(SpellingFailure::Worker(error)) if error == "opaque worker detail")
        );
    }

    /// A tiny independent full matrix checks the band, without performance or
    /// scheduling assertions. Strings are self-written exhaustive binary words.
    #[test]
    fn banded_distance_agrees_with_full_levenshtein_for_every_small_input_pair() {
        fn full(a: &[char], b: &[char]) -> usize {
            let mut row: Vec<usize> = (0..=a.len()).collect();
            for (i, b) in b.iter().enumerate() {
                let mut next = vec![i + 1];
                for (j, a) in a.iter().enumerate() {
                    next.push(
                        (row[j + 1] + 1)
                            .min(next[j] + 1)
                            .min(row[j] + usize::from(a != b)),
                    );
                }
                row = next;
            }
            row[a.len()]
        }
        let mut words = vec![Vec::<char>::new()];
        for length in 1..=4 {
            for bits in 0..1 << length {
                words.push(
                    (0..length)
                        .map(|shift| if bits & (1 << shift) == 0 { 'a' } else { 'é' })
                        .collect(),
                );
            }
        }
        let stop = AtomicBool::new(false);
        for a in &words {
            for b in &words {
                let expected = full(a, b);
                assert_eq!(
                    distance_two(a, b.iter().copied(), &stop),
                    Some((expected <= 2).then_some(expected as u8)),
                    "{a:?} {b:?}"
                );
            }
        }
        assert_eq!(
            distance_two(&['a'], "a".chars(), &AtomicBool::new(true)),
            None
        );
    }
}
