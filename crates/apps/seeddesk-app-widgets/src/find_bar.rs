//! Shared find bar and list-filter box in logical pixels (buffer-pixel callers use Canvas::at_scale
//! and pass logical points to Layout::part_at) using crate::search::fold; mail/terminal windows
//! bind Ctrl+Shift+F (and terminals own F3 and use Reading::Upwards).
//! A bar that is [`FindBar::offering_replace`] carries a second row to replace what it finds, and
//! folds onto more rows in a narrow window. The window makes the edits; the bar says what was asked.

mod occurrences;

use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;

use seeddesk_ui::{ButtonState, TextFieldModifiers};

use crate::canvas::Canvas;
use crate::controls::{self, ButtonEdge, ButtonStyle, FieldStyle, Look};
use crate::field::Field;
use crate::geom::Rect;
use crate::icon::{self, Common};
use crate::text::{Align, Text};
use crate::theme;
use crate::widget::{Hierarchy, WidgetRegion, WidgetSource};
use crate::widget_source;

pub use occurrences::{occurrences, Options};

pub const LAYOUT: WidgetSource = widget_source!(Definition);
pub const DRAW: WidgetSource = widget_source!(Draw);
pub const HIT_TEST: WidgetSource = widget_source!(HitTest);
pub const ASKED: WidgetSource = widget_source!(Action);

/// The longest phrase a find bar's box holds. Long past anything a person
/// looks for, and a stop for a key repeating into a window nobody watches.
pub const QUERY_LIMIT: usize = 256;

pub const MATCH: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .find_bar_match
    .argb();

/// What the place a find bar is showing is washed over with, in a window that
/// does not show it as its selection.
pub const MATCH_CURRENT: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .find_bar_match_current
    .argb();

const F: u32 = 0x66;
const CAPITAL_F: u32 = 0x46;
const F3: u32 = 0xffc0;
const ENTER: u32 = 0xff0d;
const KEYPAD_ENTER: u32 = 0xff8d;
const ESCAPE: u32 = 0xff1b;
const TAB: u32 = 0xff09;
/// What Shift+Tab is called.
const BACK_TAB: u32 = 0xfe20;
const UP: [u32; 2] = [0xff52, 0xff97];
const DOWN: [u32; 2] = [0xff54, 0xff99];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toward {
    Earlier,
    Later,
}

impl Toward {
    #[must_use]
    pub const fn back(self) -> Self {
        match self {
            Self::Earlier => Self::Later,
            Self::Later => Self::Earlier,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reading {
    /// From the top down, as a page is read: Enter goes to the next place
    /// down, and a fresh search shows the first place at or after where the
    /// reader is.
    #[default]
    Downwards,
    /// From the bottom up, as a terminal's scrollback is: the newest line is
    /// at the bottom, so Enter goes up to the place before, and a fresh
    /// search shows the last place at or before where the reader is.
    Upwards,
}

impl Reading {
    #[must_use]
    pub const fn onward(self) -> Toward {
        match self {
            Self::Downwards => Toward::Later,
            Self::Upwards => Toward::Earlier,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Offers {
    pub match_case: bool,
    pub whole_word: bool,
}

impl Offers {
    pub const BOTH: Self = Self {
        match_case: true,
        whole_word: true,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toggle {
    MatchCase,
    WholeWord,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    /// Open the bar, or bring the keys back to its box with what is typed
    /// there selected.
    Open,
    Step(Toward),
    Toggle(Toggle),
    Close,
    /// Hand the keys back to what the bar stands over, leaving it open.
    Leave,
    /// Something of the Replace row, which only a bar offering it ever asks.
    Replacing(Replacing),
}

/// What the Replace row asks of its window, which owns the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Replacing {
    /// Replace the match that is shown and go on to the next one.
    One,
    All,
    /// Replace only inside what was selected, or everywhere again.
    Scope,
    /// Move the keys between the two boxes.
    SwitchBox,
}

/// The bar's boxes that are typed into.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Entry {
    Query,
    Replacement,
}

impl Entry {
    #[must_use]
    pub const fn other(self) -> Self {
        match self {
            Self::Query => Self::Replacement,
            Self::Replacement => Self::Query,
        }
    }

    #[must_use]
    pub const fn part(self) -> Part {
        match self {
            Self::Query => Part::Query,
            Self::Replacement => Part::Replacement,
        }
    }
}

/// The question one list of places is the answer to. Asking it again with
/// nothing changed is what keeps a long text from being searched again for
/// every key that did not change it.
fn question(subject: impl Hash, query: &str, options: Options) -> u64 {
    let mut hasher = DefaultHasher::new();
    subject.hash(&mut hasher);
    query.hash(&mut hasher);
    options.hash(&mut hasher);
    hasher.finish()
}

/// Plain matching inputs that can safely travel to a worker without a live field.
#[derive(Clone, Debug)]
pub struct Request {
    asked: u64,
    query: String,
    options: Options,
    limit: Option<usize>,
    reading: Reading,
}
/// An answer to exactly one request. Its owner fences the document identity.
#[derive(Debug)]
pub struct SearchResult {
    asked: u64,
    query: String,
    options: Options,
    matches: Vec<Range<usize>>,
    capped: bool,
}
impl SearchResult {
    pub fn matches(&self) -> &[Range<usize>] {
        &self.matches
    }
}
impl Request {
    pub fn run(self, text: &str) -> SearchResult {
        self.run_cancellable(text, || false)
            .expect("uncancelled match")
    }
    pub fn run_cancellable(self, text: &str, cancelled: impl Fn() -> bool) -> Option<SearchResult> {
        self.run_within(text, 0..text.len(), cancelled)
    }
    /// Look only inside `scope`. The places found are counted from the start of `text`, and a
    /// whole word is one by what stands beside it in `text`, outside the scope too.
    pub fn run_within(
        self,
        text: &str,
        scope: Range<usize>,
        cancelled: impl Fn() -> bool,
    ) -> Option<SearchResult> {
        // The cap applies while scanning: a text full of occurrences never
        // holds more of them than the bar keeps.
        let keep = match (self.limit, self.reading) {
            (None, _) => occurrences::Keep::All,
            (Some(most), Reading::Downwards) => occurrences::Keep::First(most),
            (Some(most), Reading::Upwards) => occurrences::Keep::Last(most),
        };
        let (matches, capped) =
            occurrences::cancellable(text, scope, &self.query, self.options, keep, &cancelled)?;
        Some(SearchResult {
            asked: self.asked,
            query: self.query,
            options: self.options,
            matches,
            capped,
        })
    }
}

/// The Replace row of a bar that offers one.
#[derive(Clone, Debug, Default)]
struct Replacement {
    field: Field,
    open: bool,
    /// The keys are in its box rather than in the one that is searched for.
    keys: bool,
    ready: bool,
    scope_available: bool,
    limited: bool,
}

#[derive(Clone, Debug)]
pub struct FindBar {
    query: Field,
    open: bool,
    keys: bool,
    options: Options,
    offers: Offers,
    reading: Reading,
    /// Whether Ctrl+Shift+F opens it rather than Ctrl+F.
    shifted: bool,
    f3_while_open: bool,
    limit: Option<usize>,
    matches: Vec<Range<usize>>,
    capped: bool,
    current: Option<usize>,
    asked: Option<u64>,
    step_available: Option<bool>,
    results_current: bool,
    reserve_pending_readout: bool,
    replacement: Option<Box<Replacement>>,
}

impl Default for FindBar {
    fn default() -> Self {
        Self::new()
    }
}

impl FindBar {
    #[must_use]
    pub fn new() -> Self {
        Self {
            query: Field::default().with_limit(QUERY_LIMIT),
            open: false,
            keys: false,
            options: Options::default(),
            offers: Offers::default(),
            reading: Reading::Downwards,
            shifted: false,
            f3_while_open: false,
            limit: None,
            matches: Vec::new(),
            capped: false,
            current: None,
            asked: None,
            step_available: None,
            results_current: true,
            reserve_pending_readout: false,
            replacement: None,
        }
    }

    /// The same bar for a window whose text can be changed: [`FindBar::open_replace`] shows a row
    /// to replace what is found. Such a bar takes [`height_for`] rather than [`height`].
    #[must_use]
    pub fn offering_replace(mut self) -> Self {
        self.replacement = Some(Box::default());
        self
    }

    #[must_use]
    pub const fn offering(mut self, offers: Offers) -> Self {
        self.offers = offers;
        self
    }

    #[must_use]
    pub const fn reading(mut self, reading: Reading) -> Self {
        self.reading = reading;
        self
    }

    /// The same bar for a window whose Ctrl+F already means something else:
    /// Ctrl+Shift+F opens it.
    #[must_use]
    pub const fn opened_with_shift(mut self) -> Self {
        self.shifted = true;
        self
    }

    /// The same bar for a window whose F3 belongs to what runs in it — a
    /// terminal's: F3 reaches the bar only while it is open.
    #[must_use]
    pub const fn f3_only_while_open(mut self) -> Self {
        self.f3_while_open = true;
        self
    }

    #[must_use]
    pub const fn limited(mut self, most: usize) -> Self {
        self.limit = Some(most);
        self
    }

    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    #[must_use]
    pub const fn has_keys(&self) -> bool {
        self.open && self.keys
    }

    #[must_use]
    pub fn query(&self) -> &str {
        self.query.text()
    }

    #[must_use]
    pub const fn field(&self) -> &Field {
        &self.query
    }

    pub fn field_mut(&mut self) -> &mut Field {
        &mut self.query
    }

    #[must_use]
    pub const fn options(&self) -> Options {
        self.options
    }

    #[must_use]
    pub const fn offers(&self) -> Offers {
        self.offers
    }

    #[must_use]
    pub const fn order(&self) -> Reading {
        self.reading
    }

    /// Open the bar with the keys in its box and what is typed there
    /// selected, so the next thing typed replaces it; `seed`, when there is
    /// one, replaces it first — what the window has selected, say.
    pub fn open(&mut self, seed: Option<&str>) {
        if let Some(seed) = seed {
            self.query.set(seed);
        }
        self.query.select_all();
        self.open = true;
        self.keys = true;
        if let Some(replacement) = &mut self.replacement {
            replacement.keys = false;
        }
    }

    /// [`FindBar::open`] with the Replace row. The keys go to the box still to be filled in: what
    /// to look for while that is empty, and otherwise what to put in its place.
    pub fn open_replace(&mut self, seed: Option<&str>) {
        self.open(seed);
        let Some(replacement) = &mut self.replacement else {
            return;
        };
        replacement.open = true;
        replacement.field.select_all();
        replacement.keys = !self.query.is_empty();
    }

    /// Put the bar away. What was typed stays for the next time it opens.
    pub fn close(&mut self) {
        self.open = false;
        self.keys = false;
        if let Some(replacement) = &mut self.replacement {
            replacement.open = false;
            replacement.keys = false;
            replacement.limited = false;
        }
        self.forget();
    }

    pub fn give_keys(&mut self, keys: bool) {
        self.keys = keys && self.open;
    }

    /// Give the keys to one of the boxes, if it shows.
    pub fn give_keys_to(&mut self, entry: Entry) {
        self.keys = self.open;
        let shown = self.replace_is_open();
        if let Some(replacement) = &mut self.replacement {
            replacement.keys = shown && entry == Entry::Replacement;
        }
    }

    /// The box that has the keys.
    #[must_use]
    pub fn typing(&self) -> Option<Entry> {
        self.has_keys().then(|| {
            if self.replacement.as_ref().is_some_and(|row| row.keys) {
                Entry::Replacement
            } else {
                Entry::Query
            }
        })
    }

    #[must_use]
    pub fn typed_field(&self) -> Option<&Field> {
        match self.typing()? {
            Entry::Query => Some(&self.query),
            Entry::Replacement => self.replacement.as_ref().map(|row| &row.field),
        }
    }

    pub fn typed_field_mut(&mut self) -> Option<&mut Field> {
        match self.typing()? {
            Entry::Query => Some(&mut self.query),
            Entry::Replacement => self.replacement.as_mut().map(|row| &mut row.field),
        }
    }

    #[must_use]
    pub fn replace_is_open(&self) -> bool {
        self.open && self.replacement.as_ref().is_some_and(|row| row.open)
    }

    /// What to put in the place of what is found, exactly as typed.
    #[must_use]
    pub fn replacement(&self) -> &str {
        self.replacement.as_ref().map_or("", |row| row.field.text())
    }

    /// Whether the text in front can be changed, which the window says.
    pub fn set_replace_ready(&mut self, ready: bool) {
        if let Some(replacement) = &mut self.replacement {
            replacement.ready = ready;
        }
    }

    /// Whether replacing is `limited` to what was selected, and whether the window has a
    /// selection that it could be limited to.
    pub fn set_replace_scope(&mut self, available: bool, limited: bool) {
        if let Some(replacement) = &mut self.replacement {
            replacement.scope_available = available;
            replacement.limited = limited;
        }
    }

    pub fn toggle(&mut self, toggle: Toggle) {
        match toggle {
            Toggle::MatchCase if self.offers.match_case => {
                self.options.match_case = !self.options.match_case;
            }
            Toggle::WholeWord if self.offers.whole_word => {
                self.options.whole_word = !self.options.whole_word;
            }
            _ => {}
        }
    }

    /// Re-searches text only when the (subject, query, options) hash changed so long texts are not
    /// scanned twice; returns true when callers must re-settle via FindBar::settle_from.
    pub fn look(&mut self, subject: impl Hash, text: &str) -> bool {
        let asked = question(subject, self.query.text(), self.options);
        if self.asked == Some(asked) {
            return false;
        }
        self.accept(self.request_for(asked).run(text))
    }

    pub fn request(&self, subject: impl Hash) -> Request {
        self.request_for(question(subject, self.query.text(), self.options))
    }
    fn request_for(&self, asked: u64) -> Request {
        Request {
            asked,
            query: self.query.text().to_owned(),
            options: self.options,
            limit: self.limit,
            reading: self.reading,
        }
    }
    pub fn accept(&mut self, result: SearchResult) -> bool {
        if result.query != self.query.text() || result.options != self.options {
            return false;
        }
        self.matches = result.matches;
        self.capped = result.capped;
        self.current = None;
        self.asked = Some(result.asked);
        self.results_current = true;
        true
    }
    /// Optional availability held stable by an asynchronous owner. Ordinary bars use their matches.
    pub fn set_step_available(&mut self, available: Option<bool>) {
        self.step_available = available;
    }
    /// Mark snapshot freshness and reserve its pending reading for the bar's lifetime.
    pub fn set_results_current(&mut self, current: bool) {
        self.reserve_pending_readout = true;
        self.results_current = current;
    }
    pub fn set_current_index(&mut self, index: Option<usize>) {
        self.current = index.filter(|&i| i < self.matches.len());
    }

    /// Whether [`FindBar::look`] with this `subject` would search again: for
    /// a window whose text takes work to gather — a terminal's scrollback —
    /// and that gathers it only when it would be searched.
    #[must_use]
    pub fn needs_look(&self, subject: impl Hash) -> bool {
        self.asked != Some(question(subject, self.query.text(), self.options))
    }

    pub fn forget(&mut self) {
        self.matches = Vec::new();
        self.capped = false;
        self.current = None;
        self.asked = None;
    }

    /// Every place found, in the order they stand in the text.
    #[must_use]
    pub fn matches(&self) -> &[Range<usize>] {
        &self.matches
    }

    #[must_use]
    pub fn current(&self) -> Option<Range<usize>> {
        self.current
            .and_then(|index| self.matches.get(index))
            .cloned()
    }

    #[must_use]
    pub const fn current_index(&self) -> Option<usize> {
        self.current
    }

    #[must_use]
    pub fn nothing_found(&self) -> bool {
        self.results_current && !self.query().is_empty() && self.matches.is_empty()
    }

    #[must_use]
    pub fn readout(&self) -> String {
        if self.query().is_empty() {
            return String::new();
        }
        if !self.results_current {
            return if self.matches.is_empty() {
                crate::localization::text("Searching…").to_owned()
            } else {
                previous_results(self.matches.len())
            };
        }
        let count = self.matches.len();
        if count == 0 {
            return crate::localization::text("No matches").to_owned();
        }
        let more = if self.capped { "+" } else { "" };
        match self.current {
            Some(index) => crate::localization::format(
                "find.position",
                &[
                    ("index", &crate::regional::integer(index + 1)),
                    ("count", &crate::regional::integer(count)),
                    ("more", more),
                ],
            ),
            None => crate::localization::plural(
                "find.matches",
                count as u64,
                &[("more", if count == 1 { "" } else { more })],
            ),
        }
    }

    /// Selects the match at/after origin (or at/before for Reading::Upwards), wrapping at ends;
    /// matching >= origin preserves the current match as the user types another letter.
    pub fn settle_from(&mut self, origin: usize) {
        let last = self.matches.len().checked_sub(1);
        self.current = match self.reading {
            Reading::Downwards => self
                .matches
                .iter()
                .position(|range| range.start >= origin)
                .or(last.map(|_| 0)),
            Reading::Upwards => self
                .matches
                .iter()
                .rposition(|range| range.start <= origin)
                .or(last),
        };
    }

    /// Show the place after `origin`, or the one before it, coming round at
    /// either end. `origin` is where the caret stands, so the place it is
    /// already on is the one this leaves.
    pub fn step_from(&mut self, origin: usize, toward: Toward) {
        let Some(last) = self.matches.len().checked_sub(1) else {
            self.current = None;
            return;
        };
        self.current = Some(match toward {
            Toward::Later => self
                .matches
                .iter()
                .position(|range| range.start > origin)
                .unwrap_or(0),
            Toward::Earlier => self
                .matches
                .iter()
                .rposition(|range| range.start < origin)
                .unwrap_or(last),
        });
    }

    /// Steps from the current match (wrapping at ends) for windows without a caret; with no current
    /// match, Earlier picks the last and Later the first.
    pub fn step(&mut self, toward: Toward) {
        let Some(last) = self.matches.len().checked_sub(1) else {
            self.current = None;
            return;
        };
        self.current = Some(match (self.current, toward) {
            (None, Toward::Later) => 0,
            (None, Toward::Earlier) => last,
            (Some(index), Toward::Later) if index >= last => 0,
            (Some(index), Toward::Later) => index + 1,
            (Some(0), Toward::Earlier) => last,
            (Some(index), Toward::Earlier) => index.min(last + 1) - 1,
        });
    }

    /// Call before the window's own key handler so Escape closes the bar first. Handles
    /// Ctrl+F/Ctrl+Shift+F, F3/Shift+F3, Escape, and when focused Enter/Shift+Enter, Up/Down, and
    /// Tab.
    #[must_use]
    pub fn asked(&self, keysym: u32, modifiers: TextFieldModifiers) -> Option<Asked> {
        let replacing = self.replace_is_open() && self.has_keys();
        let enter = matches!(keysym, ENTER | KEYPAD_ENTER);
        if replacing && enter && modifiers.control && modifiers.alt {
            return (!modifiers.shift && !modifiers.logo)
                .then_some(Asked::Replacing(Replacing::All));
        }
        if modifiers.alt || modifiers.logo {
            return None;
        }
        if modifiers.control {
            return (matches!(keysym, F | CAPITAL_F) && modifiers.shift == self.shifted)
                .then_some(Asked::Open);
        }
        let onward = self.reading.onward();
        let onward = if modifiers.shift {
            onward.back()
        } else {
            onward
        };
        match keysym {
            F3 if self.open => Some(Asked::Step(onward)),
            F3 if !self.f3_while_open => Some(Asked::Open),
            ESCAPE if self.open => Some(Asked::Close),
            _ if !self.has_keys() => None,
            TAB | BACK_TAB if replacing => Some(Asked::Replacing(Replacing::SwitchBox)),
            _ if enter && !modifiers.shift && self.typing() == Some(Entry::Replacement) => {
                Some(Asked::Replacing(Replacing::One))
            }
            ENTER | KEYPAD_ENTER => Some(Asked::Step(onward)),
            key if UP.contains(&key) && !modifiers.shift => Some(Asked::Step(Toward::Earlier)),
            key if DOWN.contains(&key) && !modifiers.shift => Some(Asked::Step(Toward::Later)),
            TAB if !modifiers.shift => Some(Asked::Leave),
            _ => None,
        }
    }

    /// Applies bar-local actions (open/close/toggle/leave/step); windows with a caret must call
    /// FindBar::step_from instead of letting this step, then look again and scroll to
    /// FindBar::current.
    pub fn answer(&mut self, asked: Asked) {
        match asked {
            Asked::Open => self.open(None),
            Asked::Step(_) if !self.open => self.open(None),
            Asked::Step(toward) => self.step(toward),
            Asked::Toggle(toggle) => {
                self.toggle(toggle);
                self.keys = self.open;
            }
            Asked::Close => self.close(),
            Asked::Leave => self.give_keys(false),
            Asked::Replacing(Replacing::SwitchBox) => {
                if let Some(entry) = self.typing() {
                    self.give_keys_to(entry.other());
                    if let Some(field) = self.typed_field_mut() {
                        field.select_all();
                    }
                }
            }
            Asked::Replacing(Replacing::One | Replacing::All | Replacing::Scope) => {}
        }
    }

    /// What a press released on one part of the bar asks of it. The box
    /// itself asks nothing: the window's text input places the caret in it,
    /// and the window gives it the keys.
    #[must_use]
    pub fn pressed(&self, part: Part) -> Option<Asked> {
        match part {
            Part::Earlier if self.enabled(Part::Earlier) => Some(Asked::Step(Toward::Earlier)),
            Part::Later if self.enabled(Part::Later) => Some(Asked::Step(Toward::Later)),
            Part::MatchCase => Some(Asked::Toggle(Toggle::MatchCase)),
            Part::WholeWord => Some(Asked::Toggle(Toggle::WholeWord)),
            Part::Close => Some(Asked::Close),
            Part::ReplaceOne if self.enabled(part) => Some(Asked::Replacing(Replacing::One)),
            Part::ReplaceAll if self.enabled(part) => Some(Asked::Replacing(Replacing::All)),
            Part::ReplaceScope if self.enabled(part) => Some(Asked::Replacing(Replacing::Scope)),
            _ => None,
        }
    }

    #[must_use]
    pub fn enabled(&self, part: Part) -> bool {
        match part {
            Part::Earlier | Part::Later => {
                !self.matches.is_empty() && self.step_available.unwrap_or(true)
            }
            Part::MatchCase => self.offers.match_case,
            Part::WholeWord => self.offers.whole_word,
            Part::Query | Part::Close => true,
            Part::Replacement => self.replace_is_open(),
            // Only a match that is there to be seen is replaced.
            Part::ReplaceOne => self.can_replace() && self.current().is_some(),
            Part::ReplaceAll => self.can_replace() && !self.matches.is_empty(),
            Part::ReplaceScope => {
                self.replace_is_open()
                    && self
                        .replacement
                        .as_ref()
                        .is_some_and(|row| row.limited || (row.ready && row.scope_available))
            }
            Part::Readout | Part::Band => false,
        }
    }

    fn can_replace(&self) -> bool {
        self.replace_is_open()
            && self.results_current
            && self.replacement.as_ref().is_some_and(|row| row.ready)
    }

    #[must_use]
    pub fn checked(&self, part: Part) -> Option<bool> {
        match part {
            Part::MatchCase => Some(self.options.match_case),
            Part::WholeWord => Some(self.options.whole_word),
            Part::ReplaceScope => self.replacement.as_ref().map(|row| row.limited),
            _ => None,
        }
    }
}

#[must_use]
pub fn seed(selected: &str) -> Option<&str> {
    (!selected.trim().is_empty()
        && !selected.contains(['\n', '\r'])
        && selected.chars().count() <= QUERY_LIMIT)
        .then_some(selected)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filtering {
    /// Give the box the keys with what is typed in it selected, so typing
    /// replaces it.
    Focus,
    /// Empty the box, which still has the keys.
    Clear,
    /// Hand the keys back to the list: the box is already empty.
    Leave,
}

/// Handles Ctrl+F regardless of focus and Escape only while focused: first Escape clears the box,
/// second Escape (when empty) returns focus to the list.
#[must_use]
pub fn filter_key(
    keysym: u32,
    modifiers: TextFieldModifiers,
    focused: bool,
    empty: bool,
) -> Option<Filtering> {
    if modifiers.alt || modifiers.logo {
        return None;
    }
    if modifiers.control {
        return (matches!(keysym, F | CAPITAL_F) && !modifiers.shift).then_some(Filtering::Focus);
    }
    match keysym {
        ESCAPE if focused && !empty => Some(Filtering::Clear),
        ESCAPE if focused => Some(Filtering::Leave),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchBox {
    pub area: Rect,
    /// Where its line of text is drawn and a press is read against: what a
    /// window's text-input view names.
    pub text: Rect,
    pub magnifier: Rect,
    pub clear: Option<Rect>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoxPart {
    Text,
    Clear,
}

impl SearchBox {
    #[must_use]
    pub fn part_at(&self, x: f64, y: f64) -> Option<BoxPart> {
        if self.clear.is_some_and(|clear| clear.holds(x, y)) {
            Some(BoxPart::Clear)
        } else if self.area.holds(x, y) {
            Some(BoxPart::Text)
        } else {
            None
        }
    }
}

#[must_use]
pub fn lay_out_box(area: Rect, clearable: bool) -> SearchBox {
    let height = area.height.max(0);
    let mark = (height * 5 / 8).clamp(0, metric(16));
    let inset = (height - mark) / 2;
    let magnifier = Rect::new(area.x + metric(7), area.y + inset, mark, mark);
    let clear = clearable.then(|| {
        let side = (height - metric(6)).max(0);
        Rect::new(
            area.right() - metric(3) - side,
            area.y + (height - side) / 2,
            side,
            side,
        )
    });
    let left = magnifier.right() + metric(6);
    let right = clear.map_or(area.right() - controls::FIELD_TEXT_INSET, |clear| {
        clear.x - metric(2)
    });
    SearchBox {
        area,
        text: Rect::new(left, area.y, (right - left).max(0), area.height),
        magnifier,
        clear,
    }
}

fn clear_style() -> ButtonStyle {
    ButtonStyle {
        edge: ButtonEdge::Flat {
            radius: theme::role_radius(),
        },
        ..ButtonStyle::standard(Look::Plain)
    }
}

/// Draw a search box laid out by [`lay_out_box`]: its box, edged in the focus
/// colour while `focused`, the magnifying glass, its text or its `hint`, and
/// the cross in `clear`'s state while there is something to empty.
#[allow(clippy::too_many_arguments)]
pub fn paint_box(
    canvas: &mut Canvas,
    text: &Text,
    layout: &SearchBox,
    field: &Field,
    focused: bool,
    hint: &str,
    style: &FieldStyle,
    clear: ButtonState,
) {
    if layout.area.is_empty() {
        return;
    }
    controls::styled_field_box(
        canvas,
        text,
        layout.area,
        layout.text,
        field,
        focused,
        hint,
        style,
    );
    icon::draw(canvas, layout.magnifier, &Common::Search, style.hint);
    if let (Some(area), false) = (layout.clear, field.is_empty()) {
        controls::quiet_button(
            canvas,
            area,
            &clear_style(),
            clear,
            |canvas, inside, ink| {
                let mark = inside.inset(inside.height.min(inside.width) / 4);
                icon::draw(canvas, mark, &Common::Close, ink);
            },
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoxWords<'a> {
    /// What the box is for, which is also its hint: "Find a setting".
    pub label: &'a str,
    pub placed: WidgetSource,
    pub action: WidgetSource,
}

impl BoxWords<'_> {
    /// What the box is called: what it is for, and what is typed in it. An
    /// inventory names it with this as **Point at...** does.
    #[must_use]
    pub fn label(&self, field: &Field) -> String {
        if field.is_empty() {
            self.label.to_owned()
        } else {
            format!("{}: {}", self.label, field.text())
        }
    }

    /// Where the box and its cross are laid out, drawn, read and acted on,
    /// as **Point at...** and an inventory both name them.
    #[must_use]
    pub const fn sources(&self) -> [WidgetSource; 4] {
        [DRAW, HIT_TEST, self.action, self.placed]
    }
}

pub const CLEAR_LABEL: &str = "Empty the search box";

/// Describes the search box or its clear button for Point at...; returns whether the point hit the
/// box.
pub fn inspect_box(
    nodes: &mut Hierarchy,
    layout: &SearchBox,
    field: &Field,
    words: &BoxWords<'_>,
    x: f64,
    y: f64,
) -> bool {
    let Some(part) = layout.part_at(x, y) else {
        return false;
    };
    let sources = words.sources();
    nodes.push(
        words.label(field),
        "text-field",
        true,
        WidgetRegion::logical(layout.area),
        &sources,
    );
    if let (BoxPart::Clear, Some(clear)) = (part, layout.clear) {
        nodes.push(
            crate::localization::text(CLEAR_LABEL),
            "button",
            true,
            WidgetRegion::logical(clear),
            &sources,
        );
    }
    true
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    pub ground: u32,
    pub rule: u32,
    pub rule_above: bool,
    pub field: FieldStyle,
}

impl Style {
    /// The bar standing under a window's toolbar, over what it looks through.
    /// Its box says what it is for until something is typed in it, keys or
    /// not, because a bar opens with the keys in it.
    #[must_use]
    pub fn standard() -> Self {
        Self {
            ground: theme::role_chrome(),
            rule: theme::role_divider(),
            rule_above: false,
            field: FieldStyle {
                hint_with_keys: true,
                ..FieldStyle::standard()
            },
        }
    }

    #[must_use]
    pub const fn at_bottom(mut self) -> Self {
        self.rule_above = true;
        self
    }
}

#[must_use]
pub fn height() -> i32 {
    metric(36)
}

/// How tall `bar` stands in a window `width` logical pixels wide: [`height`] for an ordinary bar,
/// and as many rows as its controls need for one [`FindBar::offering_replace`].
#[must_use]
pub fn height_for(text: &Text, width: i32, bar: &FindBar) -> i32 {
    if bar.replacement.is_none() {
        return height();
    }
    let layout = lay_out_rows(text, Rect::new(0, 0, width, height()), bar);
    let lowest = layout
        .parts()
        .into_iter()
        .map(|(_, area)| area.bottom())
        .max()
        .unwrap_or(0);
    (lowest + metric(5)).max(height())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Part {
    Query,
    Readout,
    Earlier,
    Later,
    MatchCase,
    WholeWord,
    Close,
    /// The box for what to put in the place of a match.
    Replacement,
    ReplaceOne,
    ReplaceAll,
    /// Whether only what was selected is replaced in.
    ReplaceScope,
    /// The bar between its controls.
    Band,
}

/// Where the Replace row's controls stand.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReplaceLayout {
    pub area: Rect,
    /// Where its line of text is drawn and a press is read against.
    pub text: Rect,
    pub one: Rect,
    pub all: Rect,
    pub scope: Rect,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    pub area: Rect,
    pub query: SearchBox,
    pub readout: Rect,
    pub earlier: Rect,
    pub later: Rect,
    pub match_case: Option<Rect>,
    pub whole_word: Option<Rect>,
    pub close: Rect,
    pub replace: Option<ReplaceLayout>,
}

impl Layout {
    /// Where the text of one of the boxes is drawn, which the window's text input reads.
    #[must_use]
    pub fn entry_text(&self, entry: Entry) -> Option<Rect> {
        match entry {
            Entry::Query => Some(self.query.text),
            Entry::Replacement => self.replace.map(|replace| replace.text),
        }
    }

    /// The box a press at a point goes into.
    #[must_use]
    pub fn entry_at(&self, x: f64, y: f64) -> Option<Entry> {
        match self.part_at(x, y)? {
            Part::Query => Some(Entry::Query),
            Part::Replacement => Some(Entry::Replacement),
            _ => None,
        }
    }

    #[must_use]
    pub fn part_at(&self, x: f64, y: f64) -> Option<Part> {
        if !self.area.holds(x, y) {
            return None;
        }
        let replace = self.replace;
        let parts = [
            (replace.map(|row| row.scope), Part::ReplaceScope),
            (replace.map(|row| row.all), Part::ReplaceAll),
            (replace.map(|row| row.one), Part::ReplaceOne),
            (replace.map(|row| row.area), Part::Replacement),
            (Some(self.close), Part::Close),
            (self.whole_word, Part::WholeWord),
            (self.match_case, Part::MatchCase),
            (Some(self.later), Part::Later),
            (Some(self.earlier), Part::Earlier),
            (Some(self.query.area), Part::Query),
            (Some(self.readout), Part::Readout),
        ];
        Some(
            parts
                .into_iter()
                .find(|(area, _)| area.is_some_and(|area| area.holds(x, y)))
                .map_or(Part::Band, |(_, part)| part),
        )
    }

    /// Where every part stands, for an inventory asking at each of them.
    #[must_use]
    pub fn parts(&self) -> Vec<(Part, Rect)> {
        let mut parts = vec![
            (Part::Query, self.query.area),
            (Part::Readout, self.readout),
            (Part::Earlier, self.earlier),
            (Part::Later, self.later),
        ];
        parts.extend(self.match_case.map(|area| (Part::MatchCase, area)));
        parts.extend(self.whole_word.map(|area| (Part::WholeWord, area)));
        parts.push((Part::Close, self.close));
        if let Some(replace) = self.replace {
            parts.extend([
                (Part::Replacement, replace.area),
                (Part::ReplaceOne, replace.one),
                (Part::ReplaceAll, replace.all),
                (Part::ReplaceScope, replace.scope),
            ]);
        }
        parts
            .into_iter()
            .filter(|(_, area)| !area.is_empty())
            .collect()
    }
}

/// Find bar placement for buffer-pixel windows (e.g. terminals): area is in buffer pixels while bar
/// is laid out in logical pixels at scale.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Placed {
    /// The band, in the buffer's pixels.
    pub area: Rect,
    /// The bar, in logical pixels.
    pub bar: Layout,
    /// How many buffer pixels make one logical pixel.
    pub scale: i32,
}

impl Placed {
    #[must_use]
    pub fn new(text: &Text, area: Rect, scale: i32, bar: &FindBar) -> Self {
        let scale = scale.max(1);
        let logical = Rect::new(
            area.x.div_euclid(scale),
            area.y.div_euclid(scale),
            area.width / scale,
            area.height / scale,
        );
        Self {
            area,
            bar: lay_out(text, logical, bar),
            scale,
        }
    }

    /// One of the bar's logical boxes in the buffer's pixels.
    #[must_use]
    pub fn device(&self, rect: Rect) -> Rect {
        Rect::new(
            rect.x * self.scale,
            rect.y * self.scale,
            rect.width * self.scale,
            rect.height * self.scale,
        )
    }

    /// What the point `(x, y)`, in the buffer's pixels, of the band is: the
    /// band itself where the bar's logical box rounded it off.
    #[must_use]
    pub fn part_at(&self, x: f64, y: f64) -> Option<Part> {
        let scale = f64::from(self.scale.max(1));
        self.area
            .holds(x, y)
            .then(|| self.bar.part_at(x / scale, y / scale).unwrap_or(Part::Band))
    }
}

fn metric(value: i32) -> i32 {
    seeddesk_ui::appearance::metric(value)
}

const MATCH_CASE: &str = "Match case";
const WHOLE_WORD: &str = "Whole word";
const REPLACE_WITH: &str = "Replace with…";
const REPLACE_ONE: &str = "Replace";
const REPLACE_ALL: &str = "Replace all";
const REPLACE_SCOPE: &str = "In selection";
/// The narrowest a box beside other controls gets before they move to a row of their own.
const LEAST_BOX: i32 = 160;

fn previous_results(count: usize) -> String {
    crate::localization::plural("find.previous", count as u64, &[])
}

/// Lays out the bar in `area`: on one row, or on the rows [`height_for`] counted for a bar
/// [`FindBar::offering_replace`].
#[must_use]
pub fn lay_out(text: &Text, area: Rect, bar: &FindBar) -> Layout {
    if bar.replacement.is_some() {
        lay_out_rows(text, area, bar)
    } else {
        lay_out_row(text, area, bar)
    }
}

/// How wide the readout has to be for what it says, and for what it says while a search runs.
fn readout_width(text: &Text, bar: &FindBar) -> i32 {
    let size = theme::text_size();
    let mut width = text
        .measure(crate::localization::text("No matches"), size)
        .max(text.measure(&bar.readout(), size));
    if bar.replacement.is_some() {
        // Such a bar's window drops old matches when it asks again, so no count of them is shown.
        width = width.max(text.measure(crate::localization::text("Searching…"), size));
    } else if bar.reserve_pending_readout {
        // A limited asynchronous owner can publish any count through its limit.
        // Reserve both snapshot and current readings before output changes either.
        let most = bar.limit.unwrap_or(bar.matches.len());
        let number: String = crate::regional::integer(most)
            .chars()
            .map(|c| if c.is_numeric() { '8' } else { c })
            .collect();
        for reading in [
            crate::localization::text("Searching…").to_owned(),
            crate::localization::format("find.previous.reserved", &[("number", &number)]),
            crate::localization::format("find.position.reserved", &[("number", &number)]),
        ] {
            width = width.max(text.measure(&reading, size));
        }
    }
    width + metric(8)
}

/// Places controls one after another from the left, going on below where a row is full.
struct Flow {
    left: i32,
    right: i32,
    control: i32,
    x: i32,
    y: i32,
}

impl Flow {
    fn next_row(&mut self) {
        self.x = self.left;
        self.y += self.control + metric(6);
    }

    fn place(&mut self, width: i32) -> Rect {
        let width = width.min(self.right - self.left).max(0);
        if self.x > self.left && self.x + width > self.right {
            self.next_row();
        }
        let placed = Rect::new(self.x, self.y, width, self.control);
        self.x = placed.right() + metric(6);
        placed
    }

    /// The rest of the row, or all of the next one where less than `least` is left.
    fn rest(&mut self, least: i32) -> Rect {
        if self.x > self.left && self.x + least > self.right {
            self.next_row();
        }
        let placed = Rect::new(self.x, self.y, (self.right - self.x).max(0), self.control);
        self.x = self.right;
        placed
    }
}

/// [`lay_out_row`] while the box keeps room to type in beside everything else. A narrower bar
/// keeps the box beside the cross and moves the rest below them. The Replace row does the same.
fn lay_out_rows(text: &Text, area: Rect, bar: &FindBar) -> Layout {
    let size = theme::text_size();
    let label = |label: &str| text.measure(crate::localization::text(label), size) + metric(20);
    let least = metric(LEAST_BOX);
    let mut layout = lay_out_row(text, Rect::new(area.x, area.y, area.width, height()), bar);
    let mut flow = Flow {
        left: area.x + metric(8),
        right: area.right() - metric(8),
        control: layout.close.height,
        x: area.x + metric(8),
        y: layout.close.y,
    };
    if layout.query.area.width < least {
        let query = Rect::new(
            flow.left,
            flow.y,
            (layout.close.x - metric(6) - flow.left).max(0),
            flow.control,
        );
        layout.query = lay_out_box(query, false);
        flow.next_row();
        let steps = flow.place(flow.control * 2 + metric(2));
        layout.earlier = Rect::new(steps.x, steps.y, flow.control, flow.control);
        layout.later = Rect::new(
            steps.right() - flow.control,
            steps.y,
            flow.control,
            flow.control,
        );
        layout.match_case = bar.offers.match_case.then(|| flow.place(label(MATCH_CASE)));
        layout.whole_word = bar.offers.whole_word.then(|| flow.place(label(WHOLE_WORD)));
        layout.readout = flow.rest(readout_width(text, bar));
    }
    if bar.replacement.as_ref().is_some_and(|row| row.open) {
        flow.next_row();
        let [one, all, scope] = [REPLACE_ONE, REPLACE_ALL, REPLACE_SCOPE].map(label);
        let buttons = one + all + scope + 3 * metric(6);
        let beside = flow.right - flow.left - buttons;
        let box_area = if beside >= least {
            flow.place(beside.min(layout.query.area.width))
        } else {
            flow.rest(0)
        };
        layout.replace = Some(ReplaceLayout {
            area: box_area,
            text: box_area.inset_xy(controls::FIELD_TEXT_INSET, 0),
            one: flow.place(one),
            all: flow.place(all),
            scope: flow.place(scope),
        });
    }
    layout.area = area;
    layout
}

/// Lays out bar parts right-to-left, reserving fixed readout width so 9->10 does not shift the
/// input box; narrow bars drop the input box first and keep the close button.
fn lay_out_row(text: &Text, area: Rect, bar: &FindBar) -> Layout {
    let size = theme::text_size();
    let control = (area.height - metric(10)).max(0);
    let top = area.y + (area.height - control) / 2;
    let gap = metric(6);
    let at = |right: i32, width: i32| Rect::new(right - width, top, width.max(0), control);
    let close = at(area.right() - metric(8), control);
    let mut right = close.x - gap;
    let mut option = |label: &str, offered: bool| {
        offered.then(|| {
            let rect = at(right, text.measure(label, size) + metric(20));
            right = rect.x - gap;
            rect
        })
    };
    let whole_word = option(crate::localization::text(WHOLE_WORD), bar.offers.whole_word);
    let match_case = option(crate::localization::text(MATCH_CASE), bar.offers.match_case);
    let later = at(right, control);
    let earlier = at(later.x - metric(2), control);
    let readout = at(earlier.x - gap, readout_width(text, bar));
    let left = area.x + metric(8);
    let query = Rect::new(left, top, (readout.x - gap - left).max(0), control);
    Layout {
        area,
        query: lay_out_box(query, false),
        readout,
        earlier,
        later,
        match_case,
        whole_word,
        close,
        replace: None,
    }
}

/// Draw a bar laid out by [`lay_out`], `state` saying which of its buttons
/// the pointer is on or holding. A step with nowhere to go and an option the
/// window does not offer are drawn switched off whatever `state` says.
pub fn paint(
    canvas: &mut Canvas,
    text: &Text,
    layout: &Layout,
    bar: &FindBar,
    style: &Style,
    state: impl Fn(Part) -> ButtonState,
) {
    let area = layout.area;
    if area.is_empty() {
        return;
    }
    canvas.fill(area, style.ground);
    let rule_y = if style.rule_above {
        area.y
    } else {
        area.bottom() - 1
    };
    canvas.fill(Rect::new(area.x, rule_y, area.width, 1), style.rule);
    let state = |part: Part| {
        if bar.enabled(part) {
            state(part)
        } else {
            ButtonState::Disabled
        }
    };
    paint_box(
        canvas,
        text,
        &layout.query,
        &bar.query,
        bar.typing() == Some(Entry::Query),
        crate::localization::text("Find"),
        &style.field,
        ButtonState::Idle,
    );
    let colour = if bar.nothing_found() {
        theme::role_text_error()
    } else {
        theme::role_text_muted()
    };
    text.draw_in(
        canvas,
        layout.readout,
        Align::Right,
        &bar.readout(),
        theme::text_size(),
        colour,
    );
    let plain = ButtonStyle::standard(Look::Plain);
    for (part, area, mark) in [
        (Part::Earlier, layout.earlier, Common::ChevronUp),
        (Part::Later, layout.later, Common::ChevronDown),
    ] {
        controls::marked_button(canvas, area, &plain, state(part), |canvas, inside, ink| {
            let side = inside.height.min(inside.width) * 3 / 5;
            icon::draw(canvas, Rect::centred_in(inside, side, side), &mark, ink);
        });
    }
    for (part, area, label, on) in [
        (
            Part::MatchCase,
            layout.match_case,
            crate::localization::text(MATCH_CASE),
            bar.options.match_case,
        ),
        (
            Part::WholeWord,
            layout.whole_word,
            crate::localization::text(WHOLE_WORD),
            bar.options.whole_word,
        ),
    ] {
        if let Some(area) = area {
            controls::button(
                canvas,
                text,
                area,
                label,
                &ButtonStyle::choice(on),
                state(part),
            );
        }
    }
    controls::quiet_button(
        canvas,
        layout.close,
        &clear_style(),
        state(Part::Close),
        |canvas, inside, ink| {
            let mark = inside.inset(inside.height.min(inside.width) / 5);
            icon::draw(canvas, mark, &Common::Close, ink);
        },
    );
    if let (Some(placed), Some(row)) = (&layout.replace, &bar.replacement) {
        controls::styled_field_box(
            canvas,
            text,
            placed.area,
            placed.text,
            &row.field,
            bar.typing() == Some(Entry::Replacement),
            crate::localization::text(REPLACE_WITH),
            &style.field,
        );
        for (part, area, label, style) in [
            (Part::ReplaceOne, placed.one, REPLACE_ONE, plain),
            (Part::ReplaceAll, placed.all, REPLACE_ALL, plain),
            (
                Part::ReplaceScope,
                placed.scope,
                REPLACE_SCOPE,
                ButtonStyle::choice(row.limited),
            ),
        ] {
            let label = crate::localization::text(label);
            controls::button(canvas, text, area, label, &style, state(part));
        }
    }
}

/// What a window says about its find bar in a **Point at...** answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Described<'a> {
    pub label: &'a str,
    pub placed: WidgetSource,
    pub action: WidgetSource,
}

/// Describes the bar at a point for Point at... (outermost level first); returns whether the point
/// hit the bar so callers inspect underlying content only when false.
pub fn inspect(
    nodes: &mut Hierarchy,
    layout: &Layout,
    bar: &FindBar,
    words: &Described<'_>,
    x: f64,
    y: f64,
) -> bool {
    let Some(part) = layout.part_at(x, y) else {
        return false;
    };
    nodes.push(
        words.label,
        "search",
        false,
        WidgetRegion::logical(layout.area),
        &[words.placed, LAYOUT, DRAW],
    );
    let sources = [DRAW, HIT_TEST, ASKED, words.action];
    let push = |nodes: &mut Hierarchy, label: String, role: &'static str, area: Rect| {
        nodes.push(
            label,
            role,
            bar.enabled(part),
            WidgetRegion::logical(area),
            &sources,
        );
    };
    let upwards = bar.reading == Reading::Upwards;
    match part {
        Part::Query => {
            let label = if bar.query().is_empty() {
                crate::localization::text("Find: nothing typed yet").to_owned()
            } else {
                crate::localization::format_with_detail(
                    "find.query",
                    &[("query", bar.query())],
                    "Find",
                    bar.query(),
                )
            };
            push(nodes, label, "text-field", layout.query.area);
        }
        Part::Readout => {
            let readout = bar.readout();
            if !readout.is_empty() {
                nodes.push(
                    readout,
                    "text",
                    false,
                    WidgetRegion::logical(layout.readout),
                    &[DRAW, LAYOUT],
                );
            }
        }
        Part::Earlier => {
            let label = if upwards {
                crate::localization::text("Earlier match")
            } else {
                crate::localization::text("Previous match")
            };
            push(nodes, label.to_owned(), "button", layout.earlier);
        }
        Part::Later => {
            let label = if upwards {
                crate::localization::text("Later match")
            } else {
                crate::localization::text("Next match")
            };
            push(nodes, label.to_owned(), "button", layout.later);
        }
        Part::MatchCase => {
            if let Some(area) = layout.match_case {
                push(
                    nodes,
                    crate::localization::text(MATCH_CASE).to_owned(),
                    "checkbox",
                    area,
                );
            }
        }
        Part::WholeWord => {
            if let Some(area) = layout.whole_word {
                push(
                    nodes,
                    crate::localization::text(WHOLE_WORD).to_owned(),
                    "checkbox",
                    area,
                );
            }
        }
        Part::Close => push(
            nodes,
            crate::localization::text("Stop searching").to_owned(),
            "button",
            layout.close,
        ),
        Part::Replacement | Part::ReplaceOne | Part::ReplaceAll | Part::ReplaceScope => {
            if let Some(row) = &layout.replace {
                let (label, role, area) = match part {
                    Part::Replacement if bar.replacement().is_empty() => (
                        crate::localization::text("Replace with: nothing typed yet").to_owned(),
                        "text-field",
                        row.area,
                    ),
                    Part::Replacement => (
                        crate::localization::format_with_detail(
                            "find.replacement",
                            &[("replacement", bar.replacement())],
                            REPLACE_WITH,
                            bar.replacement(),
                        ),
                        "text-field",
                        row.area,
                    ),
                    Part::ReplaceOne => (
                        crate::localization::text(REPLACE_ONE).to_owned(),
                        "button",
                        row.one,
                    ),
                    Part::ReplaceAll => (
                        crate::localization::text(REPLACE_ALL).to_owned(),
                        "button",
                        row.all,
                    ),
                    _ => (
                        crate::localization::text(REPLACE_SCOPE).to_owned(),
                        "checkbox",
                        row.scope,
                    ),
                };
                push(nodes, label, role, area);
            }
        }
        Part::Band => {}
    }
    true
}

/// The current theme's match; `MATCH` keeps Original available.
pub fn role_match() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.find_bar_match.argb())
}
/// The current theme's match current; `MATCH_CURRENT` keeps Original available.
pub fn role_match_current() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.find_bar_match_current.argb())
}
#[cfg(test)]
mod tests {
    use super::{
        filter_key, height, height_for, inspect, inspect_box, lay_out, lay_out_box, paint,
        paint_box, seed, Asked as A, BoxPart, BoxWords, Described, Entry, Filtering as F, FindBar,
        Offers, Part as P, Reading, Replacing as R, Style, Toggle as Tg, Toward as T, MATCH_CASE,
    };
    use crate::controls::FieldStyle;
    use crate::field::Field;
    use crate::geom::Rect;
    use crate::test_harness::{
        TestFrame, MOD_CTRL as CTRL, MOD_CTRL_SHIFT as CTRL_SHIFT, MOD_PLAIN as PLAIN,
        MOD_SHIFT as SHIFT,
    };
    use crate::text::Text;
    use crate::theme;
    use crate::widget::{Hierarchy, WidgetSource};
    use crate::widget_source;
    use seeddesk_ui::{ButtonState, TextFieldModifiers};

    const PLACED: WidgetSource = widget_source!(Definition);
    const ACTION: WidgetSource = widget_source!(Action);
    const F3: u32 = 0xffc0;
    const ENTER: u32 = 0xff0d;
    const ESC: u32 = 0xff1b;
    const TAB: u32 = 0xff09;
    const UP: u32 = 0xff52;
    const DOWN: u32 = 0xff54;

    fn searching(query: &str, haystack: &str) -> FindBar {
        let mut bar = FindBar::new().offering(Offers::BOTH);
        bar.open(Some(query));
        bar.look("text", haystack);
        bar
    }
    fn bar_layout(text: &Text, bar: &FindBar, width: i32) -> super::Layout {
        lay_out(text, Rect::new(0, 0, width, super::height()), bar)
    }

    #[test]
    fn find_bar_keys_filters_seeds_and_part_presses() {
        let mut bar = FindBar::new();
        assert!(!bar.is_open() && !bar.has_keys());
        assert_eq!(
            (bar.asked(0x66, CTRL), bar.asked(0x46, CTRL)),
            (Some(A::Open), Some(A::Open))
        );
        bar.answer(A::Open);
        assert!(bar.is_open() && bar.has_keys());
        bar.field_mut().insert("cat");
        bar.answer(A::Leave);
        assert!(bar.is_open() && !bar.has_keys());
        bar.answer(A::Open);
        assert!(bar.has_keys() && bar.field().selected() == "cat");
        bar.field_mut().insert("dog");
        assert_eq!(bar.query(), "dog");
        bar.answer(A::Close);
        assert!(!bar.is_open() && !bar.has_keys());
        bar.open(None);
        assert_eq!(bar.query(), "dog");
        bar.open(Some("seeded"));
        assert_eq!(bar.query(), "seeded");

        let mail = FindBar::new().opened_with_shift();
        assert_eq!(
            (
                mail.asked(0x66, CTRL),
                mail.asked(0x46, CTRL_SHIFT),
                mail.asked(F3, PLAIN)
            ),
            (None, Some(A::Open), Some(A::Open))
        );
        let mut term = FindBar::new().opened_with_shift().f3_only_while_open();
        assert_eq!(
            (term.asked(0x66, CTRL), term.asked(0x46, CTRL_SHIFT)),
            (None, Some(A::Open))
        );
        assert_eq!(
            (term.asked(F3, PLAIN), term.asked(ESC, PLAIN)),
            (None, None)
        );
        term.open(None);
        assert_eq!(
            (
                term.asked(ESC, PLAIN),
                FindBar::new().asked(0x46, CTRL_SHIFT)
            ),
            (Some(A::Close), None)
        );

        let mut bar = searching("a", "a b a b a");
        for (k, m, exp) in [
            (ENTER, PLAIN, Some(A::Step(T::Later))),
            (0xff8d, PLAIN, Some(A::Step(T::Later))),
            (ENTER, SHIFT, Some(A::Step(T::Earlier))),
            (F3, PLAIN, Some(A::Step(T::Later))),
            (F3, SHIFT, Some(A::Step(T::Earlier))),
            (UP, PLAIN, Some(A::Step(T::Earlier))),
            (DOWN, PLAIN, Some(A::Step(T::Later))),
            (TAB, PLAIN, Some(A::Leave)),
            (ESC, PLAIN, Some(A::Close)),
            (0x61, PLAIN, None),
        ] {
            assert_eq!(bar.asked(k, m), exp, "{k:#x}");
        }
        bar.give_keys(false);
        assert_eq!(
            [
                bar.asked(ENTER, PLAIN),
                bar.asked(TAB, PLAIN),
                bar.asked(F3, PLAIN),
                bar.asked(ESC, PLAIN)
            ],
            [None, None, Some(A::Step(T::Later)), Some(A::Close)]
        );
        bar.close();
        assert_eq!(
            (bar.asked(ESC, PLAIN), bar.asked(F3, PLAIN)),
            (None, Some(A::Open))
        );
        assert_eq!(
            bar.asked(0x66, TextFieldModifiers { alt: true, ..CTRL }),
            None
        );

        let mut up = FindBar::new().reading(Reading::Upwards);
        up.open(None);
        assert_eq!(
            [
                up.asked(ENTER, PLAIN),
                up.asked(ENTER, SHIFT),
                up.asked(UP, PLAIN)
            ],
            [
                Some(A::Step(T::Earlier)),
                Some(A::Step(T::Later)),
                Some(A::Step(T::Earlier))
            ]
        );

        let bar = searching("a", "a a");
        for (part, exp) in [
            (P::Earlier, Some(A::Step(T::Earlier))),
            (P::Later, Some(A::Step(T::Later))),
            (P::WholeWord, Some(A::Toggle(Tg::WholeWord))),
            (P::Close, Some(A::Close)),
            (P::Query, None),
            (P::Band, None),
        ] {
            assert_eq!(bar.pressed(part), exp, "{part:?}");
        }
        for (s, exp) in [
            ("gamma", Some("gamma")),
            ("two words", Some("two words")),
            ("", None),
            ("   ", None),
            ("one\ntwo", None),
        ] {
            assert_eq!(seed(s), exp, "{s:?}");
        }
        assert_eq!(seed(&"x".repeat(super::QUERY_LIMIT + 1)), None);
        for (k, m, foc, emp, exp) in [
            (0x66, CTRL, false, false, Some(F::Focus)),
            (0x66, CTRL_SHIFT, true, true, None),
            (ESC, PLAIN, true, false, Some(F::Clear)),
            (ESC, PLAIN, true, true, Some(F::Leave)),
            (ESC, PLAIN, false, false, None),
            (0x61, PLAIN, true, false, None),
        ] {
            assert_eq!(filter_key(k, m, foc, emp), exp, "{k:#x}");
        }
    }

    /// A bar that finds and replaces, with its matches found and the first one shown.
    fn replacing(query: &str, with: &str, haystack: &str) -> FindBar {
        let mut bar = FindBar::new().offering(Offers::BOTH).offering_replace();
        bar.open_replace(Some(query));
        if let Some(row) = &mut bar.replacement {
            row.field.set(with);
        }
        bar.look("text", haystack);
        bar.settle_from(0);
        bar.set_replace_ready(true);
        bar
    }
    fn rows_layout(text: &Text, bar: &FindBar, width: i32) -> super::Layout {
        lay_out(
            text,
            Rect::new(0, 0, width, height_for(text, width, bar)),
            bar,
        )
    }
    const REPLACE_PARTS: [P; 4] = [
        P::Replacement,
        P::ReplaceOne,
        P::ReplaceAll,
        P::ReplaceScope,
    ];

    #[test]
    fn the_replace_row_opens_on_the_box_still_to_be_filled_in_and_remembers_it() {
        let mut bar = FindBar::new().offering_replace();
        bar.open(None);
        assert!(!bar.replace_is_open() && bar.typing() == Some(Entry::Query));
        bar.open_replace(None);
        assert!(bar.replace_is_open());
        assert_eq!(bar.typing(), Some(Entry::Query), "there is nothing to find");
        bar.typed_field_mut().unwrap().insert("cat");
        assert_eq!((bar.query(), bar.replacement()), ("cat", ""));

        for (key, modifiers) in [(TAB, PLAIN), (TAB, SHIFT), (0xfe20, SHIFT)] {
            let before = bar.typing().unwrap();
            let asked = bar.asked(key, modifiers).unwrap();
            assert_eq!(asked, A::Replacing(R::SwitchBox));
            bar.answer(asked);
            assert_eq!(bar.typing(), Some(before.other()), "{key:#x}");
        }
        assert_eq!(bar.typing(), Some(Entry::Replacement));
        bar.typed_field_mut().unwrap().insert("dog");
        assert_eq!((bar.query(), bar.replacement()), ("cat", "dog"));

        bar.set_replace_scope(true, true);
        bar.close();
        assert!(!bar.replace_is_open() && bar.typing().is_none());
        assert_eq!(bar.checked(P::ReplaceScope), Some(false));
        bar.open(None);
        assert!(!bar.replace_is_open(), "Find opens by itself");
        bar.open_replace(None);
        assert_eq!(bar.typing(), Some(Entry::Replacement));
        assert_eq!(bar.typed_field().unwrap().selected(), "dog");
        bar.open(None);
        assert!(bar.replace_is_open() && bar.typing() == Some(Entry::Query));
        bar.give_keys_to(Entry::Replacement);
        bar.give_keys(false);
        assert!(bar.typing().is_none() && bar.typed_field_mut().is_none());

        // A bar that offers no Replace row never has one, whatever it is asked.
        let mut plain = searching("cat", "cat");
        plain.open_replace(None);
        plain.give_keys_to(Entry::Replacement);
        assert!(!plain.replace_is_open() && plain.typing() == Some(Entry::Query));
        assert_eq!(plain.asked(TAB, PLAIN), Some(A::Leave));
        assert_eq!(plain.asked(TAB, SHIFT), None);
        assert!(REPLACE_PARTS.iter().all(|part| !plain.enabled(*part)));
    }

    #[test]
    fn replacing_is_asked_for_only_where_there_is_a_match_to_replace() {
        const CTRL_ALT: TextFieldModifiers = TextFieldModifiers { alt: true, ..CTRL };
        let mut bar = replacing("a", "b", "a a");
        for (key, modifiers, asked) in [
            (ENTER, PLAIN, Some(A::Replacing(R::One))),
            (0xff8d, PLAIN, Some(A::Replacing(R::One))),
            (ENTER, SHIFT, Some(A::Step(T::Earlier))),
            (ENTER, CTRL_ALT, Some(A::Replacing(R::All))),
            (F3, PLAIN, Some(A::Step(T::Later))),
            (DOWN, PLAIN, Some(A::Step(T::Later))),
            (ESC, PLAIN, Some(A::Close)),
        ] {
            assert_eq!(bar.asked(key, modifiers), asked, "{key:#x}");
        }
        bar.give_keys_to(Entry::Query);
        assert_eq!(bar.asked(ENTER, PLAIN), Some(A::Step(T::Later)));
        bar.give_keys(false);
        assert_eq!(bar.asked(ENTER, CTRL_ALT), None);

        let pressed = |bar: &FindBar| {
            [P::ReplaceOne, P::ReplaceAll, P::ReplaceScope].map(|part| bar.pressed(part).is_some())
        };
        assert_eq!(pressed(&bar), [true, true, false]);
        bar.set_replace_scope(true, false);
        assert_eq!(
            bar.pressed(P::ReplaceScope),
            Some(A::Replacing(R::Scope)),
            "there is a selection to keep to"
        );
        // Nothing is replaced in a text that cannot be changed, and a limit can be lifted still.
        bar.set_replace_ready(false);
        assert_eq!(pressed(&bar), [false, false, false]);
        bar.set_replace_scope(false, true);
        assert_eq!(pressed(&bar), [false, false, true]);
        bar.set_replace_ready(true);
        bar.set_results_current(false);
        assert_eq!(pressed(&bar), [false, false, true], "an answer is awaited");
        assert_eq!(pressed(&replacing("z", "b", "a a")), [false, false, false]);
        assert_eq!(bar.pressed(P::Replacement), None);
    }

    #[test]
    fn the_replace_row_keeps_every_control_inside_at_every_width_and_text_size() {
        use seeddesk_ui::appearance;
        struct Restore(appearance::Snapshot);
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(self.0.clone());
            }
        }
        let before = Restore(appearance::current());
        for size in appearance::TextSize::CHECKED {
            let mut snapshot = before.0.clone();
            snapshot.preferences.text_size = size;
            appearance::adopt(snapshot);
            let text = Text::new().expect("font");
            for language in [
                crate::regional::Language::English,
                crate::regional::Language::German,
            ] {
                let preferences = crate::regional::Preferences {
                    language,
                    ..Default::default()
                };
                crate::regional::with_preferences(&preferences, || {
                    for width in [420, 600, 960, 1600] {
                        let bar = replacing("a", "b", &"a ".repeat(1200));
                        let l = rows_layout(&text, &bar, width);
                        let parts = l.parts();
                        assert_eq!(parts.len(), 11, "{width}: nothing is dropped");
                        for (n, (part, area)) in parts.iter().enumerate() {
                            let inside = area.x >= 0
                                && area.right() <= width
                                && area.y >= 0
                                && area.bottom() <= l.area.bottom();
                            assert!(inside, "{part:?} {area:?} at {width}");
                            let (x, y) = area.middle();
                            assert_eq!(l.part_at(x, y), Some(*part), "{part:?} at {width}");
                            for (other, beside) in &parts[n + 1..] {
                                assert!(
                                    area.intersect(*beside).is_empty(),
                                    "{part:?} {area:?} covers {other:?} {beside:?} at {width}"
                                );
                            }
                        }
                        let replace = l.replace.unwrap();
                        for area in [l.query.area, replace.area] {
                            assert!(area.width >= super::metric(super::LEAST_BOX), "{width}");
                        }
                        let says = text.measure(&bar.readout(), theme::text_size());
                        assert!(l.readout.width >= says, "{width}");
                        assert_eq!(l.entry_text(Entry::Replacement), Some(replace.text));
                        let (x, y) = replace.area.middle();
                        assert_eq!(l.entry_at(x, y), Some(Entry::Replacement));
                    }
                });
            }
        }
    }

    #[test]
    fn a_wide_bar_lines_both_boxes_up_and_an_ordinary_one_keeps_its_single_row() {
        let text = Text::new().expect("font");
        let bar = replacing("a", "b", "a b a");
        let l = rows_layout(&text, &bar, 1200);
        let replace = l.replace.unwrap();
        assert_eq!(
            (replace.area.x, replace.area.width),
            (l.query.area.x, l.query.area.width)
        );
        assert!(replace.area.y >= l.query.area.bottom());
        assert!(height_for(&text, 420, &bar) > height_for(&text, 1200, &bar));

        // Without the row the bar is as tall and laid out as any other.
        let mut closed = bar.clone();
        closed.close();
        closed.open(Some("a"));
        closed.look("text", "a b a");
        let ordinary = searching("a", "a b a");
        assert_eq!(height_for(&text, 1200, &closed), height());
        assert_eq!(height_for(&text, 420, &ordinary), height());
        assert_eq!(
            rows_layout(&text, &closed, 1200),
            rows_layout(&text, &ordinary, 1200)
        );

        // Where its buttons stand does not follow what is found or whether it can be replaced.
        let mut none = replacing("zebra", "b", "a b a");
        let waiting = rows_layout(&text, &none, 1200);
        none.set_results_current(false);
        none.set_replace_scope(true, true);
        none.set_replace_ready(false);
        assert_eq!(rows_layout(&text, &none, 1200), waiting);
    }

    #[test]
    fn the_replace_row_is_painted_and_described() {
        let desc = Described {
            label: "Find in this file",
            placed: PLACED,
            action: ACTION,
        };
        let shown = |bar: &FindBar, width: i32| {
            let tall = height_for(&Text::new().expect("font"), width, bar);
            let mut placed = None;
            let frame = TestFrame::paint_text(width, tall, None, |canvas, text| {
                let l = lay_out(text, Rect::new(0, 0, width, tall), bar);
                paint(canvas, text, &l, bar, &Style::standard(), |_| {
                    ButtonState::Idle
                });
                placed = Some(l);
            })
            .keep();
            (frame, placed.unwrap())
        };
        let described = |bar: &FindBar, l: &super::Layout, part: P| {
            let area = l.parts().into_iter().find(|(p, _)| *p == part).unwrap().1;
            let (x, y) = area.middle();
            let mut nodes = Hierarchy::new();
            assert!(inspect(&mut nodes, l, bar, &desc, x, y));
            let node = nodes.finish(x, y).unwrap().nodes.pop().unwrap();
            (node.label, node.role, node.interactive)
        };
        for width in [960, 420] {
            let mut bar = replacing("cat", "", "cat cat");
            let (hint, l) = shown(&bar, width);
            let row = l.replace.unwrap();
            assert!(hint.inked(row.text, theme::role_field()) > 0, "its hint");
            assert_eq!(
                described(&bar, &l, P::Replacement),
                (
                    "Replace with: nothing typed yet".to_owned(),
                    "text-field",
                    true
                )
            );
            bar.typed_field_mut().unwrap().insert("dog");
            let (idle, l) = shown(&bar, width);
            for (part, label, role, enabled) in [
                (P::Replacement, "Replace with: dog", "text-field", true),
                (P::ReplaceOne, "Replace", "button", true),
                (P::ReplaceAll, "Replace all", "button", true),
                (P::ReplaceScope, "In selection", "checkbox", false),
                (P::Query, "Find: cat", "text-field", true),
                (P::Close, "Stop searching", "button", true),
            ] {
                assert_eq!(
                    described(&bar, &l, part),
                    (label.to_owned(), role, enabled),
                    "{width}"
                );
            }
            bar.set_replace_scope(true, true);
            let (limited, _) = shown(&bar, width);
            let corner = (row.scope.x + 4, row.scope.y + row.scope.height / 2);
            assert_ne!(
                idle.pixel(corner.0, corner.1),
                limited.pixel(corner.0, corner.1)
            );
            assert_eq!(bar.checked(P::ReplaceScope), Some(true));
        }
    }

    #[test]
    fn find_bar_stepping_settling_options_limits_and_worker_results() {
        let text = Text::new().expect("font");
        let mut bar = searching("a", "a b a b a");
        assert_eq!((bar.current(), bar.readout().as_str()), (None, "3 matches"));
        bar.answer(A::Step(T::Later));
        assert_eq!(
            (bar.current(), bar.readout().as_str()),
            (Some(0..1), "1 of 3")
        );
        bar.step(T::Later);
        bar.step(T::Later);
        assert_eq!(bar.current(), Some(8..9));
        bar.step(T::Later);
        assert_eq!(bar.current(), Some(0..1));
        bar.step(T::Earlier);
        assert_eq!(bar.current(), Some(8..9));

        let mut bar = searching("a", "a b a b a");
        bar.step(T::Earlier);
        assert_eq!(bar.current(), Some(8..9));
        for (from, dir, exp) in [
            (0, T::Later, 4..5),
            (8, T::Later, 0..1),
            (0, T::Earlier, 8..9),
            (8, T::Earlier, 4..5),
        ] {
            bar.step_from(from, dir);
            assert_eq!(bar.current(), Some(exp));
        }

        let prefs = crate::regional::Preferences {
            region: Some(crate::regional::Region::Germany),
            ..Default::default()
        };
        crate::regional::with_preferences(&prefs, || {
            let mut bar = searching("a", &"a ".repeat(1234));
            assert_eq!(bar.readout(), "1.234 matches");
            bar.settle_from(2466);
            assert_eq!(bar.readout(), "1.234 of 1.234");
            assert!(
                bar_layout(&text, &bar, 800).readout.width
                    >= text.measure(&bar.readout(), theme::text_size())
            );
        });

        let mut bar = searching("th", "the other thing");
        bar.settle_from(0);
        assert_eq!(bar.current(), Some(0..2));
        bar.field_mut().set("the");
        assert!(bar.look("text", "the other thing"));
        bar.settle_from(0);
        assert_eq!(bar.current(), Some(0..3));
        bar.field_mut().set("th");
        bar.look("text", "the other thing");
        bar.settle_from(11);
        assert_eq!(bar.current(), Some(0..2));

        let mut up = FindBar::new().reading(Reading::Upwards);
        up.open(Some("line"));
        up.look(1, "line one\nline two\nline three");
        for (from, exp) in [(usize::MAX, 18..22), (10, 9..13), (0, 0..4)] {
            up.settle_from(from);
            assert_eq!(up.current(), Some(exp));
        }

        let mut bar = searching("one", "one two one");
        assert!(
            bar.matches().len() == 2 && !bar.needs_look("text") && bar.needs_look("more output")
        );
        assert!(
            !bar.look("text", "one two one")
                && bar.look("edited", "one two")
                && bar.matches().len() == 1
        );
        bar.toggle(Tg::MatchCase);
        assert!(bar.look("edited", "one two"));
        bar.field_mut().insert("!");
        assert!(bar.needs_look("edited") && bar.look("edited", "one two"));
        bar.forget();
        assert!(bar.matches().is_empty() && bar.look("edited", "one two"));

        let mut bar = searching("cat", "Cat cat concat");
        assert_eq!(bar.matches().len(), 3);
        bar.answer(A::Toggle(Tg::MatchCase));
        bar.look("text", "Cat cat concat");
        assert_eq!(bar.matches(), [4..7, 11..14]);
        bar.answer(A::Toggle(Tg::WholeWord));
        bar.look("text", "Cat cat concat");
        assert_eq!(bar.matches(), std::slice::from_ref(&(4..7)));
        assert_eq!(
            (bar.checked(P::MatchCase), bar.checked(P::Close)),
            (Some(true), None)
        );
        let mut plain_bar = FindBar::new();
        plain_bar.toggle(Tg::MatchCase);
        assert!(!plain_bar.options().match_case && !plain_bar.enabled(P::MatchCase));

        let mut bar = searching("missing", "the other thing");
        assert!(bar.nothing_found() && bar.readout() == "No matches");
        bar.step(T::Later);
        assert_eq!(
            (bar.current(), bar.enabled(P::Later), bar.pressed(P::Later)),
            (None, false, None)
        );
        bar.field_mut().set("");
        bar.look("text", "the other thing");
        assert!(
            !bar.nothing_found()
                && bar.readout().is_empty()
                && searching("one", "one").readout() == "1 match"
        );

        let mut bar = FindBar::new().limited(3);
        bar.open(Some("a"));
        bar.look(0, "a a a a a");
        assert_eq!(
            (bar.matches(), bar.readout().as_str()),
            (&[0..1, 2..3, 4..5][..], "3+ matches")
        );
        bar.step(T::Later);
        assert_eq!(bar.readout(), "1 of 3+");
        let mut newest = FindBar::new().limited(3).reading(Reading::Upwards);
        newest.open(Some("a"));
        newest.look(0, "a a a a a");
        assert_eq!(newest.matches(), [4..5, 6..7, 8..9]);

        let hay = "a".repeat(10_000);
        for (reading, exp) in [
            (Reading::Downwards, vec![0..1, 1..2, 2..3, 3..4]),
            (
                Reading::Upwards,
                vec![9996..9997, 9997..9998, 9998..9999, 9999..10000],
            ),
        ] {
            let mut bar = FindBar::new().limited(4).reading(reading);
            bar.open(Some("a"));
            bar.look(0, &hay);
            assert!(bar.matches() == exp && bar.capped && bar.matches.capacity() <= 4);
            let res = bar.request(1).run(&hay);
            assert!(
                res.matches() == exp
                    && res.capped
                    && res.matches.capacity() <= 4
                    && bar.accept(res)
            );
            bar.close();
            assert_eq!((bar.matches.capacity(), bar.query.text()), (0, "a"));
        }

        let mut bar = FindBar::new().reading(Reading::Upwards).limited(2);
        bar.open(Some("café"));
        let ans = bar.request(1).run("Cafe\u{301} café Café");
        assert!(bar.accept(ans) && bar.matches().len() == 2);
        let stale = bar.request(2).run("café");
        bar.field_mut().set("tea");
        assert!(!bar.accept(stale));
        bar.look(3, "tea");
        bar.set_step_available(Some(false));
        assert!(!bar.enabled(P::Earlier) && bar.pressed(P::Earlier).is_none());
        bar.set_step_available(Some(true));
        assert!(bar.enabled(P::Earlier));
        bar.forget();
        assert!(
            !bar.enabled(P::Earlier) && bar.request(4).run_cancellable("tea", || true).is_none()
        );
    }

    #[test]
    fn find_bar_layout_placed_squeezed_and_stable_query_rect() {
        let text = Text::new().expect("font");
        let bar = searching("a", "a b a");
        let l = bar_layout(&text, &bar, 800);
        let order = [
            l.query.area,
            l.readout,
            l.earlier,
            l.later,
            l.match_case.unwrap(),
            l.whole_word.unwrap(),
            l.close,
        ];
        assert!(order.windows(2).all(|p| p[0].right() <= p[1].x) && l.close.right() <= 800);
        for (part, area) in l.parts() {
            let (x, y) = area.middle();
            assert_eq!(l.part_at(x, y), Some(part), "{part:?}");
        }
        assert_eq!(
            (l.part_at(2.0, 1.0), l.part_at(2.0, 100.0)),
            (Some(P::Band), None)
        );
        let pl = bar_layout(&text, &FindBar::new(), 800);
        assert!(pl.match_case.is_none() && pl.query.area.width > l.query.area.width);

        let placed = super::Placed::new(&text, Rect::new(0, 100, 1600, 72), 2, &bar);
        assert_eq!(
            (placed.bar.area, &placed.bar),
            (
                Rect::new(0, 50, 800, 36),
                &lay_out(&text, Rect::new(0, 50, 800, 36), &bar)
            )
        );
        let (cx, cy) = placed.device(placed.bar.close).middle();
        assert_eq!(
            (
                placed.part_at(cx, cy),
                placed.part_at(1.0, 101.0),
                placed.part_at(1.0, 10.0)
            ),
            (Some(P::Close), Some(P::Band), None)
        );

        let sq = bar_layout(&text, &searching("a", "a"), 60);
        assert!(sq.query.area.width == 0 && sq.close.x >= 0 && sq.close.right() <= 60);
        assert_eq!(
            sq.part_at(f64::from(sq.close.x + 2), f64::from(sq.close.y + 2)),
            Some(P::Close)
        );

        let mut grow = searching("a", &"a ".repeat(12));
        for _ in 0..9 {
            grow.step(T::Later);
        }
        let nine = bar_layout(&text, &grow, 800).query.area;
        grow.step(T::Later);
        assert_eq!(
            (
                grow.readout().as_str(),
                bar_layout(&text, &grow, 800).query.area
            ),
            ("10 of 12", nine)
        );

        let mut lim = FindBar::new().limited(4096);
        lim.open(Some("a"));
        lim.set_results_current(false);
        let q = bar_layout(&text, &lim, 1000).query.area;
        for count in [1, 9, 10, 1234, 4096, 4097] {
            lim.look(count, &"a ".repeat(count));
            lim.settle_from(0);
            assert_eq!(bar_layout(&text, &lim, 1000).query.area, q);
            lim.set_results_current(false);
            assert_eq!(bar_layout(&text, &lim, 1000).query.area, q);
            if count == 1 {
                assert_eq!(lim.readout(), "Previous results: 1 match");
            }
        }
    }

    #[test]
    fn find_bar_and_search_box_layout_and_painting() {
        let area = Rect::new(10, 10, 240, 28);
        let open = lay_out_box(area, false);
        assert!(
            open.clear.is_none()
                && open.magnifier.right() <= open.text.x
                && open.text.right() <= area.right()
        );
        let clr = lay_out_box(area, true);
        let cross = clr.clear.expect("cross");
        assert!(
            clr.text.right() <= cross.x
                && cross.right() <= area.right()
                && cross.bottom() <= area.bottom()
        );
        assert_eq!(
            clr.part_at(f64::from(cross.x + 2), f64::from(cross.y + 2)),
            Some(BoxPart::Clear)
        );
        assert_eq!(
            (clr.part_at(20.0, 20.0), clr.part_at(5.0, 5.0)),
            (Some(BoxPart::Text), None)
        );
        assert_eq!(lay_out_box(Rect::new(0, 0, 4, 4), true).text.width, 0);

        let paint_search = |field: &Field, focused: bool| {
            let l = lay_out_box(Rect::new(0, 0, 200, 30), true);
            let f = TestFrame::paint_text(200, 30, None, |c, t| {
                paint_box(
                    c,
                    t,
                    &l,
                    field,
                    focused,
                    "Find a setting",
                    &FieldStyle::standard(),
                    ButtonState::Idle,
                );
            })
            .keep();
            (f, l)
        };
        let (b, l) = paint_search(&Field::new(""), false);
        assert!(
            b.inked(l.magnifier, theme::role_field()) > 0
                && b.inked(l.text, theme::role_field()) > 0
        );
        assert_eq!(b.inked(l.clear.unwrap(), theme::role_field()), 0);
        let (b, l) = paint_search(&Field::new("wifi"), true);
        assert!(b.inked(l.clear.unwrap(), theme::role_field()) > 0);

        let paint_bar = |bar: &FindBar| {
            let (w, h) = (720, super::height());
            let mut l = None;
            let f = TestFrame::paint_text(w, h, None, |c, t| {
                let p = lay_out(t, Rect::new(0, 0, w, h), bar);
                paint(c, t, &p, bar, &Style::standard(), |_| ButtonState::Idle);
                l = Some(p);
            })
            .keep();
            (f, l.unwrap())
        };
        let mut bar = searching("a", "a b a");
        bar.step(T::Later);
        let (b, l) = paint_bar(&bar);
        assert_eq!(
            (b.pixel(2, 2), b.pixel(2, l.area.bottom() - 1)),
            (theme::role_chrome(), theme::role_divider())
        );
        assert!(
            b.inked(l.readout, theme::role_chrome()) > 0
                && b.inked(l.earlier.inset(4), theme::role_button_idle()) > 0
                && b.inked(l.close, theme::role_chrome()) > 0
        );
        let (miss, ml) = paint_bar(&searching("zebra", "a b a"));
        assert!(miss.holds(ml.readout, theme::role_text_error()));

        let mut opt = searching("a", "a");
        let (off, l) = paint_bar(&opt);
        opt.toggle(Tg::MatchCase);
        let (on, _) = paint_bar(&opt);
        let mc = l.match_case.unwrap();
        assert_ne!(
            off.pixel(mc.x + 3, mc.y + mc.height / 2),
            on.pixel(mc.x + 3, mc.y + mc.height / 2)
        );
    }

    #[test]
    fn find_bar_and_search_box_inspection() {
        let text = Text::new().expect("font");
        let desc = Described {
            label: "Find in this file",
            placed: PLACED,
            action: ACTION,
        };
        let point =
            |l: &super::Layout, area: Rect, bar: &FindBar| -> Vec<(String, &'static str, bool)> {
                let mut nodes = Hierarchy::new();
                let (x, y) = area.middle();
                assert!(inspect(&mut nodes, l, bar, &desc, x, y));
                nodes
                    .finish(x, y)
                    .unwrap()
                    .nodes
                    .into_iter()
                    .map(|n| (n.label, n.role, n.interactive))
                    .collect()
            };

        let mut bar = searching("cat", "cat cat");
        bar.step(T::Later);
        let l = bar_layout(&text, &bar, 800);
        let band = ("Find in this file".to_owned(), "search", false);
        assert_eq!(
            point(&l, l.query.area, &bar),
            [band, ("Find: cat".to_owned(), "text-field", true)]
        );
        for (area, exp) in [
            (l.later, ("Next match", "button", true)),
            (l.earlier, ("Previous match", "button", true)),
            (l.match_case.unwrap(), (MATCH_CASE, "checkbox", true)),
            (l.close, ("Stop searching", "button", true)),
            (l.readout, ("1 of 2", "text", false)),
        ] {
            let n = &point(&l, area, &bar)[1];
            assert_eq!((n.0.as_str(), n.1, n.2), exp);
        }

        let mut nothing = FindBar::new().reading(Reading::Upwards);
        nothing.open(None);
        let l = bar_layout(&text, &nothing, 800);
        assert_eq!(
            point(&l, l.query.area, &nothing)[1].0,
            "Find: nothing typed yet"
        );
        assert_eq!(
            point(&l, l.earlier, &nothing)[1],
            ("Earlier match".to_owned(), "button", false)
        );
        assert!(!inspect(
            &mut Hierarchy::new(),
            &l,
            &nothing,
            &desc,
            4.0,
            400.0
        ));

        let words = BoxWords {
            label: "Find a setting",
            placed: PLACED,
            action: ACTION,
        };
        let bl = lay_out_box(Rect::new(0, 0, 240, 28), true);
        let typed = Field::new("wifi");
        let mut nodes = Hierarchy::new();
        assert!(inspect_box(&mut nodes, &bl, &typed, &words, 20.0, 14.0));
        let ans = nodes.finish(20.0, 14.0).unwrap();
        assert_eq!(
            (ans.nodes[0].label.as_str(), ans.nodes[0].role),
            ("Find a setting: wifi", "text-field")
        );
        let c = bl.clear.unwrap();
        let (cx, cy) = (f64::from(c.x + 3), f64::from(c.y + 3));
        let mut nodes = Hierarchy::new();
        assert!(inspect_box(&mut nodes, &bl, &typed, &words, cx, cy));
        assert_eq!(
            nodes.finish(cx, cy).unwrap().nodes[1].label,
            "Empty the search box"
        );
        assert!(!inspect_box(
            &mut Hierarchy::new(),
            &bl,
            &Field::new(""),
            &words,
            400.0,
            4.0
        ));
    }
}
