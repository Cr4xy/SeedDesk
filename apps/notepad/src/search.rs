//! **Find** looking through the text in front. A short text is looked through at once; a longer
//! one on a worker that wakes the window when it is done. An answer counts only for the question
//! that still stands, and what was asked of Find meanwhile is carried out on the fresh answer.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    mpsc, Arc,
};

use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::find_bar::{
    self, Asked, Entry, Options, Replacing, Request, SearchResult, Toggle, Toward,
};

use super::{view, App, Tab};
use crate::document::{KeptRange, Version};
use crate::wake::Wake;

/// Where what the search bar asks is carried out.
pub const FIND_ACTION: WidgetSource = widget_source!(Action);

/// How long a text, in bytes, is looked through before a key is answered. A longer one would hold
/// up drawing.
const NOW_BYTES: usize = 64 * 1024;

/// Which text of the tab in front is looked through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Side {
    Document,
    /// The left side of a comparison.
    Reference,
    /// The words of the rendered page.
    Page,
}

/// Everything an answer depends on. Equal keys have equal answers.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    tab: String,
    version: Version,
    side: Side,
    /// The only part looked through, while Replace keeps to what was selected.
    scope: Option<Range<usize>>,
    query: String,
    options: Options,
}

/// What to do with the next fresh answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Act {
    /// Show the match at the caret or after it.
    Reveal,
    Step(Toward),
    /// Replace the match that is shown and go on to the next one.
    Replace,
}

/// Where the person was when they asked. Having gone elsewhere since, they are not taken back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Place {
    origin: usize,
    selection: u64,
}

struct Job {
    key: Key,
    text: Arc<str>,
    request: Request,
    ticket: u64,
}

struct Receipt {
    key: Key,
    /// Nothing once the search was called off.
    found: Option<SearchResult>,
}

impl Job {
    fn run(self, tickets: &AtomicU64) -> Receipt {
        let scope = self.key.scope.clone().unwrap_or(0..self.text.len());
        let called_off = || tickets.load(Ordering::Relaxed) != self.ticket;
        Receipt {
            found: self.request.run_within(&self.text, scope, called_off),
            key: self.key,
        }
    }
}

/// One thread for as long as the bar is open. Letting go of it ends it at its next look.
struct Worker {
    jobs: mpsc::Sender<Job>,
    answers: mpsc::Receiver<Receipt>,
}

impl Worker {
    fn start(wake: Wake, tickets: Arc<AtomicU64>) -> std::io::Result<Self> {
        struct RingAtEnd(Wake);
        impl Drop for RingAtEnd {
            fn drop(&mut self) {
                self.0.ring();
            }
        }
        let (jobs, work) = mpsc::channel::<Job>();
        let (send, answers) = mpsc::channel();
        std::thread::Builder::new()
            .name("notepad-find".into())
            .spawn(move || {
                // Let go of after `send`, so the window also hears of a worker that broke off.
                let _ring = RingAtEnd(wake.clone());
                let send = send;
                for job in work {
                    if send.send(job.run(&tickets)).is_err() {
                        break;
                    }
                    wake.ring();
                }
            })?;
        Ok(Self { jobs, answers })
    }
}

/// How a test has long texts looked through: at once, when it says so, or as the window does.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Pace {
    #[default]
    AtOnce,
    Held,
    Worker,
}

#[derive(Default)]
pub(super) struct Search {
    worker: Option<Worker>,
    /// Which job may still answer: every search called off moves it on.
    tickets: Arc<AtomicU64>,
    /// The question the bar waits for an answer to.
    asked: Option<Key>,
    /// A job is out. Only one ever is, so only one copy of the text is held.
    running: bool,
    acts: VecDeque<Act>,
    place: Place,
    #[cfg(test)]
    pub(super) pace: Pace,
    #[cfg(test)]
    held: Option<Job>,
    #[cfg(test)]
    pub(super) started: usize,
}

impl Drop for Search {
    fn drop(&mut self) {
        self.call_off();
    }
}

impl Search {
    pub(super) fn waiting(&self) -> bool {
        self.asked.is_some()
    }

    pub(super) fn busy(&self) -> bool {
        self.running
    }

    fn call_off(&mut self) {
        self.tickets.fetch_add(1, Ordering::Relaxed);
        self.asked = None;
        self.acts.clear();
    }

    /// The bar was put away.
    pub(super) fn stop(&mut self) {
        self.call_off();
        self.worker = None;
        self.running = false;
        #[cfg(test)]
        {
            self.held = None;
        }
    }

    pub(super) fn forget_acts(&mut self) {
        self.acts.clear();
    }

    fn at_once(&self, length: usize) -> bool {
        #[cfg(test)]
        if self.pace != Pace::AtOnce {
            return length == 0;
        }
        length <= NOW_BYTES || cfg!(test)
    }

    /// Hand the job to the worker. It comes back when there is none to be had.
    fn submit(&mut self, job: Job, wake: &Wake) -> Option<Job> {
        #[cfg(test)]
        {
            self.started += 1;
            if self.pace == Pace::Held {
                self.held = Some(job);
                self.running = true;
                return None;
            }
        }
        if self.worker.is_none() {
            self.worker = Worker::start(wake.clone(), self.tickets.clone()).ok();
        }
        let Some(worker) = &self.worker else {
            return Some(job);
        };
        let refused = worker.jobs.send(job).err();
        self.running = refused.is_none();
        refused.map(|refused| refused.0)
    }

    /// A finished search, or that its worker broke off.
    fn take(&mut self) -> Option<Result<Receipt, ()>> {
        let answer = match self.worker.as_ref()?.answers.try_recv() {
            Ok(receipt) => Ok(receipt),
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.worker = None;
                Err(())
            }
        };
        self.running = false;
        Some(answer)
    }
}

impl App {
    fn find_question(&self) -> Option<Key> {
        let tab = self.active_tab()?;
        // A rendered page is searched for the words it reads as, once it has been measured.
        if tab.rendering() && !tab.page_is_current() {
            return None;
        }
        let side = if tab.rendering() {
            Side::Page
        } else if tab.reference_focus() {
            Side::Reference
        } else {
            Side::Document
        };
        let scope = match tab.document.kept_range() {
            KeptRange::At(range) if side == Side::Document => Some(range.clone()),
            KeptRange::Lost if side == Side::Document => Some(0..0),
            _ => None,
        };
        Some(Key {
            tab: tab.record.id.clone(),
            version: tab.searched().version(),
            side,
            scope,
            query: self.find.query().to_owned(),
            options: self.find.options(),
        })
    }

    /// Where a search starts counting from: the caret, or — while something
    /// is selected — its beginning, so the match already being shown is the
    /// one **Next** leaves rather than the one it lands on.
    pub(super) fn find_origin(&self) -> usize {
        let margin = view::PAGE_MARGIN * self.scale.max(1);
        self.active_tab().map_or(0, |tab| {
            // On a rendered page it is the match last shown there, or else
            // the first words on the window.
            if tab.rendering() {
                return tab.page_selected().map_or_else(
                    || {
                        tab.page().map_or(0, |page| {
                            page.text_at_y(tab.markdown_scroll.pixels() - margin)
                        })
                    },
                    |selected| selected.start,
                );
            }
            let document = tab.searched();
            document
                .selection()
                .map_or_else(|| document.caret(), |range| range.start)
        })
    }

    fn find_place(&self) -> Place {
        Place {
            origin: self.find_origin(),
            selection: self
                .active_tab()
                .map_or(0, |tab| tab.searched().selection_revision()),
        }
    }

    /// What is selected, for Find to look for. The match being shown is what it looks for already,
    /// perhaps written another way.
    fn find_seed(&self) -> Option<String> {
        let tab = self.active_tab()?;
        let (range, text) = if tab.rendering() {
            (tab.page_selected(), tab.page_selected_text())
        } else {
            (tab.searched().selection(), tab.searched().selected_text())
        };
        if range.is_some() && range == self.find.current() {
            return None;
        }
        text.and_then(find_bar::seed).map(str::to_owned)
    }

    pub fn open_find(&mut self) {
        let seed = self.find_seed();
        if !self.find.is_open() {
            self.find_opening = self.find_opening.wrapping_add(1);
        }
        self.find.open(seed.as_deref());
        self.refresh_find();
    }

    /// Open the bar with its Replace row, for the whole file or only for what is selected.
    pub(super) fn open_replace(&mut self, in_selection: bool) {
        let chosen = self.chosen_text().filter(|_| in_selection);
        if in_selection && chosen.is_none() {
            return;
        }
        let seed = if in_selection { None } else { self.find_seed() };
        if !self.find.is_open() {
            self.find_opening = self.find_opening.wrapping_add(1);
        }
        if let Some(tab) = self.active_tab_mut() {
            tab.document.keep_range(chosen);
        }
        self.find.open_replace(seed.as_deref());
        self.refresh_find();
        self.settle_replace();
    }

    pub fn close_find(&mut self) {
        if self.find.is_open() {
            self.find.close();
            self.search.stop();
            for tab in &mut self.tabs {
                tab.document.keep_range(None);
            }
            self.redraw = true;
        }
    }

    pub fn toggle_find(&mut self, toggle: Toggle) {
        self.find.answer(Asked::Toggle(toggle));
        self.refresh_find();
    }

    /// Show the next match, or the one before it. With no search open this
    /// starts one, because that is what the key was asking for.
    pub fn find_step(&mut self, toward: Toward) {
        if !self.find.is_open() {
            self.open_find();
            return;
        }
        self.relook();
        self.ask_find(Act::Step(toward));
    }

    pub fn find_asked(&mut self, asked: Asked) {
        match asked {
            Asked::Open => self.open_find(),
            Asked::Step(toward) => self.find_step(toward),
            Asked::Toggle(toggle) => self.toggle_find(toggle),
            Asked::Close => self.close_find(),
            Asked::Leave => {
                // Tab hands the typing back to the text rather than landing
                // in either of them, which is the only way out that is not
                // Escape.
                self.find.give_keys(false);
                self.redraw = true;
            }
            Asked::Replacing(Replacing::One) => self.replace_one(),
            Asked::Replacing(Replacing::All) => self.replace_every_match(),
            Asked::Replacing(Replacing::Scope) => self.toggle_replace_scope(),
            Asked::Replacing(Replacing::SwitchBox) => {
                self.find.answer(asked);
                self.redraw = true;
            }
        }
    }

    /// Whether the bar takes `asked` although it has no match to offer yet: it is carried out on
    /// the answer being waited for.
    pub(super) fn find_defers(&self, asked: Asked) -> bool {
        self.search.waiting()
            && matches!(
                asked,
                Asked::Step(_) | Asked::Replacing(Replacing::One | Replacing::All)
            )
    }

    /// What Find looks for may have changed: look again and show the first match.
    pub(super) fn refresh_find(&mut self) {
        self.look(true);
        self.redraw = true;
    }

    /// The box that has the keys was typed into. What is put in the place of a match changes
    /// nothing about what is found.
    pub(super) fn find_typed(&mut self) {
        if self.find.typing() != Some(Entry::Replacement) {
            self.refresh_find();
        }
        self.redraw = true;
    }

    /// Looks again when the tab, its text or the question changed, and never moves the caret.
    pub(super) fn relook(&mut self) {
        self.look(false);
    }

    pub(super) fn look(&mut self, reveal: bool) {
        if !self.find.is_open() {
            return;
        }
        let Some(key) = self.find_question() else {
            // No answer fits what is in front. A page is looked through once it is measured.
            self.search.call_off();
            self.find.forget();
            self.find.set_results_current(self.active_tab().is_none());
            return;
        };
        if !self.find.needs_look(&key) {
            return;
        }
        if self.search.asked.as_ref() != Some(&key) {
            self.search.call_off();
            self.find.forget();
            self.search.asked = Some(key.clone());
        }
        if reveal && !self.search.acts.contains(&Act::Reveal) {
            self.later(Act::Reveal);
        }
        if self.search.running {
            // Its receipt, which is on its way, asks this question.
            self.find.set_results_current(false);
            return;
        }
        let Some(text) = self.active_tab().map(searched_text) else {
            return;
        };
        let request = self.find.request(&key);
        if self.search.at_once(text.len()) {
            let scope = key.scope.clone().unwrap_or(0..text.len());
            if let Some(found) = request.run_within(text, scope, || false) {
                self.adopt(&key, found);
            }
            return;
        }
        let job = Job {
            text: Arc::from(text),
            request,
            ticket: self.search.tickets.load(Ordering::Relaxed),
            key,
        };
        self.find.set_results_current(false);
        self.redraw = true;
        if let Some(job) = self.search.submit(job, &self.wake) {
            // This machine has no thread to spare, so the window waits for the answer.
            let receipt = job.run(&self.search.tickets);
            self.receive(receipt);
        }
    }

    /// Take every finished search.
    pub(super) fn poll_search(&mut self) {
        while let Some(answer) = self.search.take() {
            match answer {
                Ok(receipt) => self.receive(receipt),
                Err(()) => {
                    self.close_find();
                    self.report_trouble(crate::messages::notice(
                        "Notepad could not finish searching. Open Find to try again.",
                        &[],
                    ));
                }
            }
        }
    }

    fn receive(&mut self, receipt: Receipt) {
        let Receipt { key, found } = receipt;
        let fresh = self.find.is_open()
            && self.search.asked.as_ref() == Some(&key)
            && self.find_question().as_ref() == Some(&key);
        match found.filter(|_| fresh) {
            Some(found) => self.adopt(&key, found),
            None => self.relook(),
        }
    }

    fn adopt(&mut self, key: &Key, found: SearchResult) {
        if !self.find.accept(found) {
            return;
        }
        self.search.asked = None;
        self.find_on_page = key.side == Side::Page;
        self.find_in_reference = key.side == Side::Reference;
        self.find.settle_from(self.find_origin());
        self.redraw = true;
        self.carry_out();
    }

    /// Do `act` now, or on the answer being waited for.
    pub(super) fn ask_find(&mut self, act: Act) {
        self.later(act);
        if !self.search.waiting() {
            self.carry_out();
        }
        self.redraw = true;
    }

    fn later(&mut self, act: Act) {
        let place = self.find_place();
        if self.search.place != place {
            self.search.acts.clear();
            self.search.place = place;
        }
        self.search.acts.push_back(act);
    }

    fn carry_out(&mut self) {
        let mut acts = std::mem::take(&mut self.search.acts);
        if self.search.place != self.find_place() {
            return;
        }
        while let Some(act) = acts.pop_front() {
            match act {
                Act::Reveal => self.show_current_match(),
                Act::Step(toward) => {
                    let origin = self.find_origin();
                    self.find.step_from(origin, toward);
                    self.show_current_match();
                }
                Act::Replace => self.replace_shown_match(),
            }
            if self.search.waiting() {
                // A replacement changed the text: the rest is for what is found in it now.
                self.search.acts.append(&mut acts);
            }
        }
    }

    /// Whatever a test held back is looked through and answered. False when there was nothing.
    #[cfg(test)]
    pub(super) fn step_search_for_test(&mut self) -> bool {
        let Some(job) = self.search.held.take() else {
            return false;
        };
        let receipt = job.run(&self.search.tickets);
        self.search.running = false;
        self.receive(receipt);
        true
    }
}

fn searched_text(tab: &Tab) -> &str {
    match tab.page().filter(|_| tab.rendering()) {
        Some(page) => page.text.as_str(),
        None => tab.searched().text(),
    }
}
