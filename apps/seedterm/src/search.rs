//! Find over a revision-fenced terminal snapshot using the shared `seeddesk_app_widgets::find_bar`.
//! Wrapped rows join across lines and map matched byte ranges back to cell columns, accounting for
//! 2-column wide characters and 0-column combining scalars.

use crate::grid::Line;
use crate::screen::Screen;
use seeddesk_app_widgets::find_bar::{
    FindBar, Offers, Options, Part, Reading, Request, SearchResult as Found, Toward,
};
use seeddesk_app_window::shell::calloop::channel;
use seeddesk_ui::stable_list::StableList;
use std::ops::Range;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    mpsc, Arc,
};

/// The most places a search keeps. The scrollback holds ten thousand lines,
/// and a word found on every one is not a list anybody walks through.
pub const MOST_HITS: usize = 4096;
/// One stretch of a found place; a wrapped match has one stretch per row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hit {
    /// The line, numbered the way a selection numbers it.
    pub line: u64,
    /// The columns, the last one not included.
    pub start: usize,
    pub end: usize,
    /// Which of the bar's places this stretch belongs to.
    pub index: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    tab: u64,
    epoch: u64,
    revision: u64,
    query: String,
    options: Options,
    session: u64,
}
impl Key {
    fn same_corpus(&self, other: &Self) -> bool {
        self.tab == other.tab
            && self.epoch == other.epoch
            && self.query == other.query
            && self.options == other.options
            && self.session == other.session
    }
}
#[derive(Clone, Copy)]
pub enum Navigation {
    Reveal,
    Step(Toward),
}
struct Snapshot {
    key: Key,
    lines: Vec<(u64, Line)>,
}
struct Job {
    snapshot: Snapshot,
    request: Request,
    ticket: u64,
}
struct Matches {
    found: Found,
    hits: Vec<Hit>,
    revisions: Vec<(u64, u64)>,
}
pub struct Receipt {
    key: Key,
    found: Option<Matches>,
}
impl Job {
    fn run(self, cancel: impl Fn() -> bool) -> Receipt {
        let key = self.snapshot.key.clone();
        let found = (|| {
            let text = Scrollback::read(&self.snapshot, &cancel)?;
            let found = self.request.run_cancellable(&text.text, &cancel)?;
            let hits = text.hits(&self.snapshot, found.matches(), &cancel)?;
            let revisions = self
                .snapshot
                .lines
                .iter()
                .map(|(n, l)| (*n, l.revision()))
                .collect();
            Some(Matches {
                found,
                hits,
                revisions,
            })
        })();
        Receipt { key, found }
    }
}
struct Worker {
    send: mpsc::SyncSender<Job>,
    cancellation: Arc<AtomicU64>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.cancellation.fetch_add(1, Ordering::Relaxed);
    }
}

/// Only the active corpus is cached; while a worker is busy, later turns update desired without
/// taking another snapshot.
pub struct Search {
    pub bar: FindBar,
    /// Every found place as its row stretches, oldest first.
    pub hits: Vec<Hit>,
    desired: Option<Key>,
    installed: Option<Key>,
    running: Option<Key>,
    revisions: Vec<(u64, u64)>,
    navigation: Option<Navigation>,
    anchor: Option<(u64, usize)>,
    worker: Option<Worker>,
    incoming: Option<channel::Channel<Receipt>>,
    availability: StableList<bool, bool>,
    pointer_press: bool,
    pub trouble: Option<String>,
    session: u64,
    failed: bool,
    #[cfg(test)]
    inline: bool,
    #[cfg(test)]
    manual: Option<Job>,
    #[cfg(test)]
    manual_mode: bool,
    #[cfg(test)]
    pub scans: usize,
}
impl Default for Search {
    fn default() -> Self {
        Self {
            bar: FindBar::new()
                .offering(Offers::BOTH)
                .opened_with_shift()
                .f3_only_while_open()
                .reading(Reading::Upwards)
                .limited(MOST_HITS),
            hits: Vec::new(),
            desired: None,
            installed: None,
            running: None,
            revisions: Vec::new(),
            navigation: None,
            anchor: None,
            worker: None,
            incoming: None,
            availability: StableList::default(),
            pointer_press: false,
            trouble: None,
            session: 0,
            failed: false,
            #[cfg(test)]
            inline: true,
            #[cfg(test)]
            manual: None,
            #[cfg(test)]
            manual_mode: false,
            #[cfg(test)]
            scans: 0,
        }
    }
}
impl Search {
    fn key(&self, tab: u64, screen: &Screen) -> Key {
        let (epoch, revision) = screen.identity();
        Key {
            tab,
            epoch,
            revision,
            query: self.bar.query().to_owned(),
            options: self.bar.options(),
            session: self.session,
        }
    }
    pub fn take_incoming(&mut self) -> Option<channel::Channel<Receipt>> {
        self.incoming.take()
    }
    pub fn worker_failed(&mut self) {
        self.running = None;
        self.worker = None;
        self.failed = true;
        self.trouble =
            Some(crate::locale::text("SeedTerm could not finish searching the scrollback.").into());
    }
    pub fn pointer(&mut self, over: bool) -> bool {
        if let Some(ready) = self.availability.pointer(over) {
            self.bar.set_step_available(Some(ready));
            return true;
        }
        false
    }
    pub fn press(&mut self, part: Part) {
        self.pointer_press = true;
        self.availability.press(self.bar.enabled(part));
    }
    pub fn release(&mut self) -> bool {
        self.pointer_press = false;
        self.availability.release().unwrap_or(false)
    }
    pub fn settle_availability(&mut self) {
        if let Some(ready) = self.availability.take_ready() {
            self.bar.set_step_available(Some(ready));
        }
    }
    fn offer_available(&mut self, ready: bool) {
        if let Some(ready) = self.availability.offer(ready) {
            self.bar.set_step_available(Some(ready));
        }
    }
    pub fn keyboard_navigation(&mut self) {
        if !self.pointer_press && !self.hits.is_empty() {
            self.bar.set_step_available(Some(true));
        }
    }
    pub fn subject_replaced(&self, tab: u64, screen: &Screen) -> bool {
        self.desired
            .as_ref()
            .is_some_and(|old| !old.same_corpus(&self.key(tab, screen)))
    }
    #[cfg(test)]
    pub fn needs_fresh(&self, tab: u64, screen: &Screen) -> bool {
        self.installed.as_ref() != Some(&self.key(tab, screen))
    }
    pub fn reconcile(
        &mut self,
        tab: u64,
        screen: &Screen,
        navigation: Option<Navigation>,
    ) -> Option<u64> {
        if !self.bar.is_open() {
            return None;
        }
        let key = self.key(tab, screen);
        let replace = self
            .desired
            .as_ref()
            .is_none_or(|old| !old.same_corpus(&key));
        if replace {
            self.failed = false;
            if let Some(worker) = &self.worker {
                worker.cancellation.fetch_add(1, Ordering::Relaxed);
            }
            self.hits.clear();
            self.revisions.clear();
            self.installed = None;
            self.bar.forget();
            self.anchor = None;
            self.navigation = None;
            self.availability.reset();
            self.pointer_press = false;
            self.bar.set_step_available(Some(false));
        }
        self.desired = Some(key.clone());
        if let Some(navigation) = navigation {
            self.navigation = Some(navigation);
        }
        if self.installed.as_ref() == Some(&key) {
            return self.navigate(screen);
        }
        self.bar.set_results_current(false);
        if self.running.is_some() || self.failed {
            return None;
        }
        #[cfg(test)]
        {
            self.scans += 1;
        }
        // While an alternate screen is showing, hide primary scrollback just as
        // `terminal_text` does so Find only matches visible alternate content.
        let begin = if screen.modes.alternate {
            screen.maximum_view()
        } else {
            0
        };
        let snapshot = Snapshot {
            key: key.clone(),
            lines: (begin..screen.total_rows())
                .filter_map(|row| {
                    screen
                        .line(row)
                        .map(|line| (screen.number_of(row), line.clone()))
                })
                .collect(),
        };
        let request = self.bar.request(&key);
        #[cfg(test)]
        if self.inline || self.manual_mode {
            let job = Job {
                snapshot,
                request,
                ticket: 0,
            };
            self.running = Some(key);
            if self.inline {
                self.receive(job.run(|| false));
                return self.navigate(screen);
            }
            self.manual = Some(job);
            return None;
        }
        {
            if self.worker.is_none() {
                let (send, work) = mpsc::sync_channel::<Job>(1);
                let (answers, incoming) = channel::channel();
                let cancellation = Arc::new(AtomicU64::new(0));
                let cancelled = cancellation.clone();
                match std::thread::Builder::new()
                    .name("seedterm-find".into())
                    .spawn(move || {
                        while let Ok(job) = work.recv() {
                            let ticket = job.ticket;
                            let receipt = job.run(|| cancelled.load(Ordering::Relaxed) != ticket);
                            if answers.send(receipt).is_err() {
                                break;
                            }
                        }
                    }) {
                    Ok(_detached) => {
                        self.worker = Some(Worker { send, cancellation });
                        self.incoming = Some(incoming);
                    }
                    Err(error) => {
                        self.failed = true;
                        self.trouble = Some(format!(
                            "{} {error}",
                            crate::locale::text("SeedTerm could not search the scrollback.")
                        ));
                        return None;
                    }
                }
            }
            let worker = self.worker.as_ref().expect("worker was installed");
            let ticket = worker.cancellation.load(Ordering::Relaxed);
            match worker.send.try_send(Job {
                snapshot,
                request,
                ticket,
            }) {
                Ok(()) => self.running = Some(key),
                Err(error) => {
                    self.failed = true;
                    self.trouble = Some(format!(
                        "{} {error}",
                        crate::locale::text("SeedTerm could not search the scrollback.")
                    ));
                }
            }
            None
        }
    }
    pub fn receive(&mut self, receipt: Receipt) -> bool {
        if self.running.as_ref() != Some(&receipt.key) {
            return false;
        }
        self.running = None;
        let Some(desired) = &self.desired else {
            return false;
        };
        if !self.bar.is_open() || !desired.same_corpus(&receipt.key) {
            return false;
        }
        let Some(Matches {
            found,
            hits,
            revisions,
        }) = receipt.found
        else {
            return false;
        };
        let anchor = self.current_anchor().or(self.anchor);
        if !self.bar.accept(found) {
            return false;
        }
        self.hits = hits;
        self.revisions = revisions;
        let selected = anchor
            .and_then(|anchor| {
                self.hits
                    .iter()
                    .find(|h| (h.line, h.start) == anchor)
                    .or_else(|| self.hits.iter().rev().find(|h| (h.line, h.start) <= anchor))
            })
            .or_else(|| self.hits.last())
            .map(|h| h.index);
        self.bar.set_current_index(selected);
        self.anchor = self.current_anchor();
        let current = desired == &receipt.key;
        self.installed = Some(receipt.key);
        self.bar.set_results_current(current);
        self.offer_available(!self.hits.is_empty());
        true
    }
    fn current_anchor(&self) -> Option<(u64, usize)> {
        let index = self.bar.current_index()?;
        self.hits
            .iter()
            .find(|h| h.index == index)
            .map(|h| (h.line, h.start))
    }
    fn navigate(&mut self, screen: &Screen) -> Option<u64> {
        let navigation = self.navigation.take()?;
        if let Navigation::Step(toward) = navigation {
            self.bar.step(toward);
        }
        self.anchor = self.current_anchor();
        let line = self.current_line()?;
        let row = screen.row_of(line)?;
        let revision = screen.line(row)?.revision();
        self.revisions
            .binary_search_by_key(&line, |(n, _)| *n)
            .ok()
            .filter(|&i| self.revisions[i].1 == revision)
            .map(|_| line)
    }
    pub fn current_line(&self) -> Option<u64> {
        self.current_anchor().map(|(line, _)| line)
    }
    pub fn on_line(&self, line: u64) -> &[Hit] {
        let from = self.hits.partition_point(|hit| hit.line < line);
        let to = self.hits.partition_point(|hit| hit.line <= line);
        &self.hits[from..to]
    }
    pub fn on_line_at(&self, line: u64, revision: u64) -> &[Hit] {
        if self
            .revisions
            .binary_search_by_key(&line, |(n, _)| *n)
            .ok()
            .is_some_and(|i| self.revisions[i].1 == revision)
        {
            self.on_line(line)
        } else {
            &[]
        }
    }
    pub fn close(&mut self) {
        self.bar.close();
        self.hits = Vec::new();
        self.revisions = Vec::new();
        self.desired = None;
        self.installed = None;
        self.running = None;
        self.navigation = None;
        self.anchor = None;
        self.availability.reset();
        self.pointer_press = false;
        self.session = self.session.wrapping_add(1);
        self.failed = false;
        self.worker = None;
        self.incoming = None;
        #[cfg(test)]
        {
            self.manual = None;
        }
    }
    #[cfg(test)]
    pub fn controlled(&mut self) {
        self.inline = false;
        self.manual_mode = true;
    }
    #[cfg(test)]
    pub fn take_receipt(&mut self) -> Option<Receipt> {
        self.manual.take().map(|job| job.run(|| false))
    }
    #[cfg(test)]
    pub fn look(&mut self, tab: u64, screen: &Screen) -> bool {
        let changed = self.needs_fresh(tab, screen);
        self.reconcile(tab, screen, Some(Navigation::Reveal));
        changed
    }
}

struct Scrollback {
    text: String,
    rows: Vec<(usize, usize)>,
}
impl Scrollback {
    fn read(snapshot: &Snapshot, cancel: &impl Fn() -> bool) -> Option<Self> {
        let mut text = String::new();
        let mut rows = Vec::new();
        for (row, (_, line)) in snapshot.lines.iter().enumerate() {
            if cancel() {
                return None;
            }
            rows.push((text.len(), row));
            let start = text.len();
            let mut padding = 0;
            for (n, cluster) in line.clusters(0, line.logical_columns()).enumerate() {
                if n % 256 == 0 && cancel() {
                    return None;
                }
                if !line.wrapped && cluster.padding() {
                    padding += 1;
                    continue;
                }
                text.extend(std::iter::repeat_n(' ', padding));
                padding = 0;
                text.extend(cluster.scalars());
            }
            if !line.wrapped {
                text.push('\n');
            }
            debug_assert!(text.len() >= start);
        }
        Some(Self { text, rows })
    }
    fn hits(
        &self,
        snapshot: &Snapshot,
        matches: &[Range<usize>],
        cancel: &impl Fn() -> bool,
    ) -> Option<Vec<Hit>> {
        let mut hits = Vec::new();
        for (index, range) in matches.iter().enumerate() {
            if cancel() {
                return None;
            }
            let first = self
                .rows
                .partition_point(|&(start, _)| start <= range.start)
                .saturating_sub(1);
            for (position, &(start, row)) in self.rows.iter().enumerate().skip(first) {
                if start >= range.end {
                    break;
                }
                let end = self
                    .rows
                    .get(position + 1)
                    .map_or(self.text.len(), |&(next, _)| next);
                let (from, to) = (range.start.max(start), range.end.min(end));
                if from >= to {
                    continue;
                }
                let (number, line) = &snapshot.lines[row];
                if let Some((start, end)) = columns(line, from - start, to - start) {
                    hits.push(Hit {
                        line: *number,
                        start,
                        end,
                        index,
                    });
                }
            }
        }
        Some(hits)
    }
}
fn columns(line: &Line, from: usize, to: usize) -> Option<(usize, usize)> {
    let mut byte = 0;
    let mut start = None;
    for cluster in line.clusters(0, line.logical_columns()) {
        let next = byte + cluster.utf8_len();
        if start.is_none() && next > from {
            start = Some(cluster.column);
        }
        if next >= to {
            return start.map(|start| (start, cluster.column + cluster.span));
        }
        byte = next;
    }
    start.map(|start| (start, line.logical_columns()))
}

#[cfg(test)]
mod tests {
    use super::{Hit, Search};
    use crate::screen::Screen;

    fn screen(columns: usize, bytes: &[u8]) -> Screen {
        let mut screen = Screen::new(columns, 4);
        screen.feed(bytes);
        screen
    }

    fn searched(screen: &Screen, phrase: &str) -> Search {
        let mut search = Search::default();
        search.bar.open(Some(phrase));
        search.look(1, screen);
        search
    }

    #[track_caller]
    fn reconcile_and_receive(search: &mut Search, screen: &Screen) -> bool {
        search.reconcile(1, screen, None);
        let receipt = search.take_receipt().unwrap();
        search.receive(receipt)
    }

    #[test]
    fn busy_search_holds_one_snapshot_and_latest_navigation_runs_once() {
        let mut screen = screen(20, b"one\r\none\r\none");
        let mut search = Search::default();
        search.controlled();
        search.bar.open(Some("one"));
        search.reconcile(1, &screen, Some(super::Navigation::Reveal));
        assert!(search.hits.is_empty());
        assert_eq!(search.bar.readout(), "Searching…");
        screen.feed(b"\r\nlast");
        search.reconcile(
            1,
            &screen,
            Some(super::Navigation::Step(
                seeddesk_app_widgets::find_bar::Toward::Earlier,
            )),
        );
        search.reconcile(
            1,
            &screen,
            Some(super::Navigation::Step(
                seeddesk_app_widgets::find_bar::Toward::Later,
            )),
        );
        assert_eq!(search.scans, 1);
        let receipt = search.take_receipt().unwrap();
        assert!(search.receive(receipt));
        assert!(search.bar.readout().starts_with("Previous results:"));
        search.reconcile(1, &screen, None);
        assert_eq!(search.scans, 2);
        let receipt = search.take_receipt().unwrap();
        assert!(search.receive(receipt));
        assert_eq!(search.reconcile(1, &screen, None), Some(0));
        assert_eq!(search.bar.current_index(), Some(0));
        assert_eq!(search.reconcile(1, &screen, None), None);
    }

    #[test]
    fn replacement_queries_and_closed_sessions_refuse_late_receipts() {
        let screen = screen(20, b"one two");
        let mut search = Search::default();
        search.controlled();
        search.bar.open(Some("one"));
        search.reconcile(1, &screen, None);
        let old = search.take_receipt().unwrap();
        search.bar.field_mut().set("two");
        search.reconcile(1, &screen, None);
        assert!(!search.receive(old));
        search.reconcile(1, &screen, None);
        let old = search.take_receipt().unwrap();
        search.close();
        search.bar.open(Some("two"));
        search.reconcile(1, &screen, None);
        assert!(!search.receive(old));
        let fresh = search.take_receipt().unwrap();
        assert!(search.receive(fresh));
        assert_eq!((search.hits[0].start, search.hits[0].end), (4, 7));
    }

    #[test]
    fn disabled_press_never_inherits_new_matches_and_snapshots_fence_changed_rows() {
        let mut screen = screen(20, b"empty");
        let mut search = Search::default();
        search.controlled();
        search.bar.open(Some("one"));
        reconcile_and_receive(&mut search, &screen);
        search.pointer(true);
        search.press(seeddesk_app_widgets::find_bar::Part::Earlier);
        screen.feed(b"\r\none");
        reconcile_and_receive(&mut search, &screen);
        assert!(!search
            .bar
            .enabled(seeddesk_app_widgets::find_bar::Part::Earlier));
        assert!(!search.release());
        search.settle_availability();
        assert!(!search
            .bar
            .enabled(seeddesk_app_widgets::find_bar::Part::Earlier));
        search.pointer(false);
        assert!(search
            .bar
            .enabled(seeddesk_app_widgets::find_bar::Part::Earlier));
        screen.feed(b"\r\none");
        search.reconcile(1, &screen, None);
        screen.feed(b"\r\x1b[Kgone");
        reconcile_and_receive(&mut search, &screen);
        let row = 2;
        let line = screen.number_of(row);
        assert!(search
            .on_line_at(line, screen.line(row).unwrap().revision())
            .is_empty());
    }

    #[test]
    fn corpus_identity_changes_only_for_feed_resize_and_replacement() {
        let mut screen = screen(20, b"one");
        let before = screen.identity();
        screen.resize(20, 4);
        screen.scroll_view(1);
        assert_eq!(screen.identity(), before);
        screen.resize(21, 4);
        assert_eq!(screen.identity().0, before.0);
        assert_ne!(screen.identity().1, before.1);
        let resize = screen.identity();
        screen.feed(b"\x1b[?1049h");
        assert_ne!(screen.identity().0, resize.0);
        let alternate = screen.identity();
        screen.feed(b"\x1b[?1049l");
        assert_ne!(screen.identity().0, alternate.0);
        let primary = screen.identity();
        screen.feed(b"\x1bc");
        assert_ne!(screen.identity().0, primary.0);
    }

    #[test]
    fn combining_bytes_map_to_the_base_cells() {
        let screen = screen(12, "cafe\u{301} 漢\u{308}".as_bytes());
        let search = searched(&screen, "e\u{301}");
        assert_eq!((search.hits[0].start, search.hits[0].end), (3, 4));
        let search = searched(&screen, "漢");
        assert_eq!((search.hits[0].start, search.hits[0].end), (5, 7));
    }

    #[test]
    fn every_line_is_looked_through_and_the_newest_place_is_shown() {
        let screen = screen(20, b"make all\r\nls\r\nmake clean\r\n");
        let search = searched(&screen, "MAKE");
        assert_eq!(
            search.hits,
            [
                Hit {
                    line: 0,
                    start: 0,
                    end: 4,
                    index: 0
                },
                Hit {
                    line: 2,
                    start: 0,
                    end: 4,
                    index: 1
                },
            ]
        );
        assert_eq!(search.bar.current_index(), Some(1));
        assert_eq!(search.current_line(), Some(2));
        assert_eq!(search.on_line(2).len(), 1);
        assert!(search.on_line(1).is_empty());
    }

    #[test]
    fn a_word_the_terminal_wrapped_is_found_on_both_rows() {
        let screen = screen(10, b"0123456789abc\r\n");
        let search = searched(&screen, "89ab");
        assert_eq!(
            search.hits,
            [
                Hit {
                    line: 0,
                    start: 8,
                    end: 10,
                    index: 0
                },
                Hit {
                    line: 1,
                    start: 0,
                    end: 2,
                    index: 0
                },
            ],
            "one place, standing on two rows"
        );
    }

    #[test]
    fn a_place_after_a_double_width_character_is_drawn_in_its_own_columns() {
        let screen = screen(20, "東京 tower\r\n".as_bytes());
        let search = searched(&screen, "tower");
        assert_eq!(
            search.hits,
            [Hit {
                line: 0,
                start: 5,
                end: 10,
                index: 0
            }],
            "two columns for each of the two wide characters, then the space"
        );
        let search = searched(&screen, "京");
        assert_eq!((search.hits[0].start, search.hits[0].end), (2, 4));
    }

    #[test]
    fn the_scrollback_is_read_again_only_once_it_changed() {
        let mut screen = screen(20, b"one\r\n");
        let mut search = searched(&screen, "one");
        assert!(!search.look(1, &screen), "nothing moved on");
        assert!(search.look(2, &screen), "another tab");
        screen.feed(b"one again\r\n");
        assert!(
            search.look(2, &screen),
            "the screen carries its own revision"
        );
        assert!(!search.look(2, &screen), "unchanged corpus");
        assert_eq!(search.bar.matches().len(), 2);
    }

    #[test]
    fn match_case_whole_word_and_alternate_screen_exclusion() {
        let screen = screen(30, b"make Make remake\r\n");
        let mut search = Search::default();
        search.bar.open(Some("make"));
        search.look(1, &screen);
        assert_eq!(search.hits.len(), 3);
        search
            .bar
            .toggle(seeddesk_app_widgets::find_bar::Toggle::MatchCase);
        search.look(1, &screen);
        assert_eq!(search.hits.len(), 2);
        search
            .bar
            .toggle(seeddesk_app_widgets::find_bar::Toggle::WholeWord);
        search.look(1, &screen);
        assert_eq!(search.hits.len(), 1);
        assert_eq!((search.hits[0].start, search.hits[0].end), (0, 4));

        // Primary scrollback stays hidden while alternate screen is active.
        let mut alt = screen;
        alt.feed(b"primary_secret\r\n\r\n\r\n\r\n\r\n\x1b[?1049halt_only");
        assert!(alt.maximum_view() > 0);
        let secret = searched(&alt, "primary_secret");
        assert!(secret.hits.is_empty());
        let visible = searched(&alt, "alt_only");
        assert_eq!(visible.hits.len(), 1);
    }

    #[test]
    fn wrapped_search_excludes_padding_but_keeps_real_spaces() {
        for (width, bytes, wider, phrase, spans) in [
            (10, "abcdefghijkl\r\n", 20, "ijkl", [(0, 8, 10), (1, 0, 2)]),
            (2, "a東\r\n", 2, "a東", [(0, 0, 1), (1, 0, 2)]),
            (5, "abcd efgh\r\n", 5, "d e", [(0, 3, 5), (1, 0, 1)]),
        ] {
            let mut screen = screen(width, bytes.as_bytes());
            screen.resize(wider, 4);
            let search = searched(&screen, phrase);
            assert_eq!(
                search
                    .hits
                    .iter()
                    .map(|h| (h.line, h.start, h.end))
                    .collect::<Vec<_>>(),
                spans
            );
        }
    }

    #[test]
    fn a_closed_search_forgets_what_it_found() {
        let screen = screen(20, b"one\r\n");
        let mut search = searched(&screen, "one");
        search.close();
        assert!(search.hits.is_empty() && !search.bar.is_open());
        assert_eq!(search.bar.query(), "one", "and keeps what was typed");
    }
}
