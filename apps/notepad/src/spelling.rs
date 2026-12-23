//! Lazy local English spelling review: 1 running + 1 replaceable waiting task (retiring canceled
//! workers before release), no fallback dictionary, no mutation/persistence/network.
//! Checks UTF-8 letter+internal-apostrophe tokens (ASCII/Latin-1/Ext-A/B/Ext-Additional; skips
//! digits/underscores/combining marks whole; 1-to-1 case only, no sharp-s->SS;
//! exact/title/ALL-CAPS; either apostrophe); Ignore/Next don't wrap, and a correction goes on
//! behind its replacement.

use crate::{
    authoring::{Edit, EditPlan},
    document::Version,
};
use seeddesk_app_storage::saved::OperationTask;
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashSet},
    ops::Range,
    sync::{atomic::AtomicBool, atomic::Ordering, mpsc, Arc, OnceLock},
};

/// Called off the window thread, only for a requested review.
pub type DictionaryProvider =
    Arc<dyn Fn() -> Result<Arc<Dictionary>, DictionaryError> + Send + Sync>;

/// The English word list Notepad is built with, indexed by the first review that asks for it and
/// kept for every later one. Called on a review's worker, never by the window.
pub fn embedded_dictionary() -> Result<Arc<Dictionary>, DictionaryError> {
    static INDEXED: OnceLock<Arc<Dictionary>> = OnceLock::new();
    if let Some(dictionary) = INDEXED.get() {
        return Ok(dictionary.clone());
    }
    let dictionary = Arc::new(Dictionary::from_text(include_str!(
        "../third-party/spelling/en_US-size60-A1.txt"
    ))?);
    Ok(INDEXED.get_or_init(|| dictionary).clone())
}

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

    /// What stands before and after the word on its own line, as far as a panel could show it.
    pub fn surroundings(&self) -> (String, String) {
        const SHOWN: usize = 400;
        let plain = |c: char| if c.is_control() { ' ' } else { c };
        let mut before: Vec<char> = self.text[..self.range.start]
            .chars()
            .rev()
            .take_while(|c| *c != '\n')
            .take(SHOWN)
            .map(plain)
            .collect();
        before.reverse();
        let after: String = self.text[self.range.end..]
            .chars()
            .take_while(|c| *c != '\n')
            .take(SHOWN)
            .map(plain)
            .collect();
        let before: String = before.into_iter().collect();
        (before.trim_start().to_owned(), after.trim_end().to_owned())
    }

    /// Whether `replacement` may stand for the word: one line of something else.
    pub fn accepts(&self, replacement: &str) -> bool {
        let breaks = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
        !replacement.trim().is_empty()
            && !replacement.contains(breaks)
            && replacement != self.word()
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
    /// Spellings passed for the rest of the review, as [`folded`] writes them.
    ignored: Arc<HashSet<String>>,
    dictionary: Option<Arc<Dictionary>>,
}

pub struct Spelling {
    active: Option<Review>,
    state: ReviewState,
    suggestions: SuggestionState,
    running: Option<Running>,
    waiting: Option<Job>,
    /// Rung once a worker's answer is there to take.
    wake: crate::wake::Wake,
    /// Tests run the work where it is asked for, unless they are about the worker itself.
    #[cfg(test)]
    pub threaded: bool,
}

impl Spelling {
    pub fn new(wake: crate::wake::Wake) -> Self {
        Self {
            active: None,
            state: ReviewState::Closed,
            suggestions: SuggestionState::NotRequested,
            running: None,
            waiting: None,
            wake,
            #[cfg(test)]
            threaded: false,
        }
    }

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
                running.task = Some(OperationTask::ready(task.finish_for_test()));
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
            Arc::make_mut(&mut review.ignored).insert(folded(issue.word()));
        }
        self.scan_on();
        Ok(())
    }

    /// Looks for the next unknown word from where the review stands.
    fn scan_on(&mut self) {
        let job = self.next_job(|review, dictionary| Work::Scan {
            dictionary,
            cursor: review.cursor,
            ignored: review.ignored.clone(),
        });
        self.state = ReviewState::Working;
        self.suggestions = SuggestionState::NotRequested;
        self.submit(job);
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

    /// One checked edit for a grouped Undo transaction. The caller rechecks the live target first,
    /// and says through [`Spelling::corrected`] that it was made.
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
        if !issue.accepts(replacement) {
            return Err(SpellingError::InvalidReplacement);
        }
        Ok(EditPlan {
            scope: review.scope.clone(),
            affected: 1,
            edits: vec![Edit {
                range: issue.range.clone(),
                replacement: replacement.to_owned(),
            }],
        })
    }

    /// `issue` was replaced by `inserted` bytes, which made the document `version` of `text`: the
    /// review goes on behind them, still within its scope and past every ignored spelling.
    pub fn corrected(&mut self, issue: &Issue, inserted: usize, version: Version, text: Arc<str>) {
        let Some(review) = &mut self.active else {
            return;
        };
        review.fence.version = version;
        review.text = text;
        review.scope.end = review.scope.end - issue.range.len() + inserted;
        review.cursor = issue.range.start + inserted;
        self.scan_on();
    }

    /// Where the review looks, moved along by its own corrections.
    pub fn scope(&self) -> Option<Range<usize>> {
        self.active.as_ref().map(|review| review.scope.clone())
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
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let work = move || Ok(job.execute(&stop));
        // The receipt ends once the answer can be taken, and only then is the window woken.
        let (receipt, finished) = mpsc::channel();
        let ring = self.wake.ringer();
        let wake = move || {
            drop(receipt);
            ring();
        };
        #[cfg(not(test))]
        let task = OperationTask::start(work, wake);
        // Ready tasks make completion order an explicit test input. No test
        // relies on a scheduler, sleep or elapsed time.
        #[cfg(test)]
        let task = if self.threaded {
            OperationTask::start(work, wake)
        } else {
            let answer = work();
            wake();
            Ok(OperationTask::ready(answer))
        };
        match task {
            Ok(task) => {
                self.running = Some(Running {
                    fence,
                    task: Some(task),
                    cancel,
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
            // Dropping the receiver frees memory immediately; the receipt keeps the slot busy
            // until the worker retires.
            running.task = None;
            running.cancel.store(true, Ordering::Relaxed);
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
    task: Option<OperationTask<Answer>>,
    cancel: Arc<AtomicBool>,
    finished: mpsc::Receiver<()>,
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
        ignored: Arc<HashSet<String>>,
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

impl Job {
    fn execute(self, cancel: &AtomicBool) -> Answer {
        if cancel.load(Ordering::Relaxed) {
            return Answer::Canceled;
        }
        let (dictionary, cursor, ignored) = match self.action {
            Work::Begin(provider) => {
                let dictionary = match provider() {
                    Ok(dictionary) => dictionary,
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

/// One UTF-8 blob, the offset of every distinct word in it, and scalar-length buckets over those
/// offsets. No word is copied, so the embedded list costs its offsets alone.
#[derive(Debug)]
pub struct Dictionary {
    blob: Cow<'static, str>,
    starts: Vec<usize>,
    buckets: BTreeMap<usize, Range<usize>>,
}

impl Dictionary {
    /// Indexes one word to a line.
    pub fn from_text(blob: impl Into<Cow<'static, str>>) -> Result<Self, DictionaryError> {
        let blob = blob.into();
        // Scalar length first, then exact UTF-8 bytes, independent of locale.
        let mut words: Vec<(usize, &str, usize)> = Vec::new();
        let mut offset = 0;
        for (line, record) in blob.split_inclusive('\n').enumerate() {
            let word = record.strip_suffix('\n').unwrap_or(record);
            let word = word.strip_suffix('\r').unwrap_or(word);
            if word.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return Err(DictionaryError::InvalidLine { line: line + 1 });
            }
            if !word.is_empty() {
                words.push((word.chars().count(), word, offset));
            }
            offset += record.len();
        }
        if words.is_empty() {
            return Err(DictionaryError::Empty);
        }
        words.sort_unstable();
        words.dedup_by_key(|(_, word, _)| *word);
        let mut buckets = BTreeMap::new();
        for (index, (length, _, _)) in words.iter().enumerate() {
            buckets
                .entry(*length)
                .and_modify(|range: &mut Range<usize>| range.end = index + 1)
                .or_insert(index..index + 1);
        }
        let starts = words.into_iter().map(|(_, _, start)| start).collect();
        Ok(Self {
            blob,
            starts,
            buckets,
        })
    }

    fn exact(&self, word: &str) -> bool {
        self.exact_case(word, Case::Exact)
    }

    fn knows(&self, word: &str) -> bool {
        self.lists(word)
            || matches!(plain_apostrophes(word), Cow::Owned(plain) if self.lists(&plain))
    }

    fn lists(&self, word: &str) -> bool {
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

    /// The likeliest words within two edits, likeliest first, written with the case and the
    /// apostrophe `word` has. Among equally near ones, those of the same letters come first, since
    /// letters are swapped and apostrophes left out more often than a letter is mistaken, and then
    /// those that begin alike.
    fn suggest(&self, word: &str, cancel: &AtomicBool) -> Option<Vec<String>> {
        const RETURNED: usize = 8;
        let length = word.chars().count();
        let lengths = length.saturating_sub(2)..=length.saturating_add(2);
        let mut found = Vec::new();
        if self.buckets.range(lengths.clone()).next().is_some() {
            let typographic = word.contains('\u{2019}');
            let query: Vec<char> = plain_apostrophes(word).chars().collect();
            let letters = letters_of(query.iter().copied());
            let style = case_of(word);
            for start in self
                .buckets
                .range(lengths)
                .flat_map(|(_, bucket)| &self.starts[bucket.clone()])
            {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let candidate = word_at(&self.blob, *start);
                let case = match (style, case_of(candidate)) {
                    (Case::Upper, Case::Lower | Case::Title) => Case::Upper,
                    (Case::Title, Case::Lower) => Case::Title,
                    _ => Case::Exact,
                };
                let cased = || {
                    candidate
                        .chars()
                        .enumerate()
                        .map(|(index, c)| case_char(c, index, case))
                };
                let Some(distance) = distance_two(&query, cased()).filter(|d| *d > 0) else {
                    continue;
                };
                let output: String = cased()
                    .map(|c| {
                        if typographic && c == '\'' {
                            '\u{2019}'
                        } else {
                            c
                        }
                    })
                    .collect();
                if supported_word(&output) {
                    let other_letters = letters_of(cased()) != letters;
                    let other_start = cased().next() != query.first().copied();
                    found.push((distance, other_letters, other_start, output));
                }
            }
        }
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        found.sort_unstable();
        // Words that differ only in case can come out the same.
        found.dedup();
        found.truncate(RETURNED);
        Some(found.into_iter().map(|(.., word)| word).collect())
    }
}

fn letters_of(word: impl Iterator<Item = char>) -> Vec<char> {
    let mut letters: Vec<char> = word.filter(|c| !apostrophe(*c)).collect();
    letters.sort_unstable();
    letters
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

fn english_letter(c: char) -> bool {
    c.is_ascii_alphabetic()
        || (matches!(c as u32, 0x00c0..=0x024f | 0x1e00..=0x1eff) && c.is_alphabetic())
}

fn apostrophe(c: char) -> bool {
    matches!(c, '\'' | '\u{2019}')
}

/// `word` with the apostrophe the dictionary is written with.
fn plain_apostrophes(word: &str) -> Cow<'_, str> {
    if word.contains('\u{2019}') {
        Cow::Owned(word.replace('\u{2019}', "'"))
    } else {
        Cow::Borrowed(word)
    }
}

/// How an ignored spelling is remembered: without its case or its kind of apostrophe.
fn folded(word: &str) -> String {
    plain_apostrophes(word).to_lowercase()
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
    ignored: &HashSet<String>,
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
            && !dictionary.knows(word)
            && !ignored.contains(&folded(word))
        {
            return Some(Some(range));
        }
    }
    Some(None)
}

/// Optimal string alignment distance, where two neighbouring letters in the wrong order are one
/// edit, or None beyond two edits. Only the five diagonals such a distance can run along are kept.
fn distance_two(query: &[char], candidate: impl Iterator<Item = char>) -> Option<u8> {
    const FAR: u8 = 3;
    // After `rows` candidate letters, cell `d` is the distance to the query's first
    // `rows + d - 2` letters.
    let mut before = [FAR; 5];
    let mut previous = [FAR, FAR, 0, 1, 2];
    let mut last = None;
    let mut rows = 0_usize;
    for c in candidate {
        rows += 1;
        let mut current = [FAR; 5];
        for d in 0..5 {
            let Some(j) = (rows + d).checked_sub(2).filter(|j| *j <= query.len()) else {
                continue;
            };
            let mut least = FAR;
            if j == 0 {
                least = rows as u8;
            } else {
                least = least.min(previous[d] + u8::from(query[j - 1] != c));
                if j > 1 && query[j - 2] == c && last == Some(query[j - 1]) {
                    least = least.min(before[d] + 1);
                }
            }
            if d > 0 {
                least = least.min(current[d - 1] + 1);
            }
            if d < 4 {
                least = least.min(previous[d + 1] + 1);
            }
            current[d] = least;
        }
        if current == [FAR; 5] {
            return None;
        }
        (before, previous, last) = (previous, current, Some(c));
    }
    let cell = (query.len() + 2).checked_sub(rows)?;
    previous
        .get(cell)
        .copied()
        .filter(|distance| *distance < FAR)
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
        Arc::new(Dictionary::from_text(words.to_owned()).unwrap())
    }

    fn provider(words: &str) -> DictionaryProvider {
        let words = words.to_owned();
        Arc::new(move || Dictionary::from_text(words.clone()).map(Arc::new))
    }

    fn issue(model: &Spelling) -> Issue {
        let ReviewState::Issue(issue) = model.state() else {
            panic!("expected selected issue, got {:?}", model.state());
        };
        issue.clone()
    }

    fn review(text: &str, scope: Range<usize>, words: &str) -> Spelling {
        let mut model = Spelling::new(Default::default());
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
        assert_eq!(
            Dictionary::from_text("\n\r\n").unwrap_err(),
            DictionaryError::Empty
        );
        for bad in ["cat\n dog", "cat\nword word", "cat\nwo\0rd"] {
            assert_eq!(
                Dictionary::from_text(bad).unwrap_err(),
                DictionaryError::InvalidLine { line: 2 }
            );
        }
    }

    #[test]
    fn english_case_is_exact_then_lower_title_or_all_capitals_without_normalization() {
        let dictionary = dictionary("cat\ncafé\nLondon\niPhone\nNASA\nstraße\ncan't\n");
        for word in [
            "cat", "Cat", "CAT", "café", "Café", "CAFÉ", "London", "LONDON", "iPhone", "NASA",
            "straße", "can't", "Can't", "CAN'T", "can’t", "Can’t", "CAN’T",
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
            "cant",
        ] {
            assert!(!dictionary.knows(word), "{word}");
        }
    }

    #[test]
    fn tokens_keep_byte_offsets_apostrophes_and_skip_unsupported_runs_whole() {
        let text = "猫 abc猫 abc123 a_b cafe\u{301} 'can't' can’r-known café ☃ mispell";
        let mut model = review(text, 0..text.len(), "can't\nknown\ncafé\n");
        let selected = issue(&model);
        assert_eq!(selected.word(), "can’r");
        let at = text.find("can’r").unwrap();
        assert_eq!(selected.range(), at..at + "can’r".len());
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
        let mut model = Spelling::new(Default::default());
        for range in [8..9, 0..text.len() + 1, text.len()..0] {
            assert_eq!(
                model.begin(VERSION, Arc::from(text), range, provider("cat")),
                Err(SpellingError::InvalidScope)
            );
            assert!(model.running.is_none());
        }
    }

    #[test]
    fn next_skips_one_occurrence_ignore_skips_a_spelling_in_any_case_only_in_this_review() {
        let text = "wrng wrng Wrng WRNG don’r Don'r last";
        let mut model = review(text, 0..text.len(), "cat");
        let first = issue(&model);
        model.next(VERSION, &first).unwrap();
        assert!(model.poll(VERSION));
        let second = issue(&model);
        assert_eq!(second.range(), 5..9);
        assert_eq!(model.next(VERSION, &first), Err(SpellingError::Stale));
        model.ignore(VERSION, &second).unwrap();
        assert!(model.poll(VERSION));
        let third = issue(&model);
        assert_eq!(third.word(), "don’r");
        model.ignore(VERSION, &third).unwrap();
        assert!(model.poll(VERSION));
        let last = issue(&model);
        assert_eq!(last.word(), "last");
        model.next(VERSION, &last).unwrap();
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
    fn the_likeliest_word_comes_first_in_the_case_and_apostrophe_of_the_unknown_one() {
        let embedded = embedded_dictionary().unwrap();
        assert!(Arc::ptr_eq(&embedded, &embedded_dictionary().unwrap()));
        for word in ["don’t", "can’t", "it’s", "Don’t", "IT’S", "don't"] {
            assert!(embedded.knows(word), "{word}");
        }
        let stop = AtomicBool::new(false);
        for (word, first) in [
            ("teh", "the"),
            ("Teh", "The"),
            ("TEH", "THE"),
            ("recieve", "receive"),
            ("thier", "their"),
            ("freind", "friend"),
            ("dont", "don't"),
            ("does’nt", "doesn’t"),
            ("seperate", "separate"),
        ] {
            let words = embedded.suggest(word, &stop).unwrap();
            assert_eq!(words[0], first, "{word}: {words:?}");
            assert!(words.len() <= 8);
            let distinct: HashSet<_> = words.iter().collect();
            assert_eq!(distinct.len(), words.len(), "{words:?}");
        }
        assert_eq!(distance_two(&['f', 'o', 'r', 'm'], "from".chars()), Some(1));
    }

    #[test]
    fn corrections_go_on_behind_the_replacement_within_the_moved_scope() {
        let mut text = String::from("wrng thecat Wrng wellknown cot wrng cot");
        let scope = 5..text.rfind(" wrng").unwrap();
        let mut version = VERSION;
        let mut model = review(&text, scope, "cat\nthe\nwell\nknown");
        for (word, replacement) in [
            ("thecat", "the cat"),
            ("wellknown", "well-known"),
            ("cot", "c"),
        ] {
            let mut selected = issue(&model);
            if selected.word() == "Wrng" {
                model.ignore(version, &selected).unwrap();
                assert!(model.poll(version));
                selected = issue(&model);
            }
            assert_eq!(selected.word(), word);
            for refused in ["", "  ", "cat\n", "a\tb", "a\u{2028}b", word] {
                assert!(!selected.accepts(refused));
                assert_eq!(
                    model.correction(version, &text, &selected, refused),
                    Err(SpellingError::InvalidReplacement)
                );
            }
            let plan = model
                .correction(version, &text, &selected, replacement)
                .unwrap();
            assert_eq!(plan.scope, model.scope().unwrap());
            assert_eq!(plan.affected, 1);
            assert_eq!(
                plan.edits,
                [Edit {
                    range: selected.range(),
                    replacement: replacement.into()
                }]
            );
            text.replace_range(selected.range(), replacement);
            version.revision += 1;
            model.corrected(
                &selected,
                replacement.len(),
                version,
                Arc::from(text.as_str()),
            );
            assert_eq!(
                model.correction(version, &text, &selected, replacement),
                Err(SpellingError::Stale),
                "a corrected word is not corrected again"
            );
            assert!(model.poll(version));
        }
        assert!(matches!(model.state(), ReviewState::Complete));
        assert_eq!(text, "wrng the cat Wrng well-known c wrng cot");
        assert_eq!(&text[model.scope().unwrap()], "the cat Wrng well-known c");
    }

    #[test]
    fn an_issue_says_what_stands_around_it_on_its_line() {
        let text = "before\n\tsay \u{1}teh word\r\nafter";
        let model = review(text, 0..text.len(), "before\nsay\nword\nafter");
        assert_eq!(
            issue(&model).surroundings(),
            ("say  ".to_owned(), " word".to_owned())
        );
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
                Ok(dictionary("cat"))
            })
        };
        let mut model = Spelling::new(Default::default());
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
                Ok(dictionary("cat"))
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
        let mut model = Spelling::new(Default::default());
        model
            .begin(VERSION, snapshot, 0..3, provider("cat"))
            .unwrap();
        let loaded = dictionary("cat");
        let weak_dictionary = Arc::downgrade(&loaded);
        model.running.as_mut().unwrap().task = Some(OperationTask::ready(Ok(Answer::Found {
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
            Some(OperationTask::ready(Err("late worker error".into())));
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
                Ok(dictionary("cat"))
            })
        };
        let mut model = Spelling::new(Default::default());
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
        let failing = provider("cat\ntwo words");
        model
            .begin(VERSION, Arc::from("draft"), 0..5, failing)
            .unwrap();
        assert!(model.poll(VERSION));
        assert!(matches!(
            model.state(),
            ReviewState::Failed(SpellingFailure::Dictionary(DictionaryError::InvalidLine {
                line: 2
            }))
        ));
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
            Some(OperationTask::ready(Err("opaque worker detail".into())));
        model.finish_for_test(VERSION);
        assert!(
            matches!(model.state(), ReviewState::Failed(SpellingFailure::Worker(error)) if error == "opaque worker detail")
        );
    }

    /// A tiny independent full matrix checks the band, without performance or
    /// scheduling assertions. Strings are self-written exhaustive binary words.
    #[test]
    fn banded_distance_agrees_with_full_alignment_for_every_small_input_pair() {
        fn full(a: &[char], b: &[char]) -> usize {
            let mut rows: Vec<Vec<usize>> = vec![(0..=a.len()).collect()];
            for i in 1..=b.len() {
                let mut next = vec![i];
                for j in 1..=a.len() {
                    let mut least = (rows[i - 1][j] + 1)
                        .min(next[j - 1] + 1)
                        .min(rows[i - 1][j - 1] + usize::from(a[j - 1] != b[i - 1]));
                    if i > 1 && j > 1 && a[j - 1] == b[i - 2] && a[j - 2] == b[i - 1] {
                        least = least.min(rows[i - 2][j - 2] + 1);
                    }
                    next.push(least);
                }
                rows.push(next);
            }
            rows[b.len()][a.len()]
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
        for a in &words {
            for b in &words {
                let expected = full(a, b);
                assert_eq!(
                    distance_two(a, b.iter().copied()),
                    (expected <= 2).then_some(expected as u8),
                    "{a:?} {b:?}"
                );
            }
        }
    }
}
