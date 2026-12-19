//! Modal spelling panel over the window using the shared dialog; keeps the chosen scope and
//! English-only notice visible.
//! Delegates strictly to crate::app::spelling_review actions and retains Issue only while shown.

use std::ops::Range;

use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_widgets::dialog;
use seeddesk_app_widgets::keys::Key;
use seeddesk_ui::ButtonState;

use crate::app::App;
use crate::document::Version;
use crate::field::TextField;
use crate::spelling::{Issue, ReviewState, SuggestionState};

/// How much of an unknown word the panel's title repeats.
const WORD_SHOWN: usize = 60;
const SUGGESTIONS_SHOWN: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Cancel,
    Suggest,
    Ignore,
    Next,
    Apply,
    ReviewAgain,
    Close,
}

impl Answer {
    pub fn label(self) -> &'static str {
        crate::messages::text(match self {
            Self::Cancel => "Cancel",
            Self::Suggest => "Suggestions",
            Self::Ignore => "Ignore",
            Self::Next => "Next",
            Self::Apply => "Apply",
            Self::ReviewAgain => "Review again",
            Self::Close => "Close",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Answer(Answer),
    /// The replacement box.
    Field,
    /// The panel between its controls.
    Panel,
    /// Outside the panel, which a press on does nothing.
    Scrim,
}

pub struct SpellingPanel {
    /// The issue on show, and only while it is shown.
    issue: Option<Issue>,
    /// Which issue that is, so a new one starts with an empty box.
    shown: Option<(Range<usize>, Version)>,
    /// What replaces the word. A refused action keeps what was typed.
    pub replacement: TextField,
    /// Whether ready suggestions already put their first into the box.
    filled: bool,
    /// Where the review looks, as the person chose it: the selection, or
    /// the whole file.
    scope: Option<(Range<usize>, bool)>,
}

impl Default for SpellingPanel {
    fn default() -> Self {
        Self {
            issue: None,
            shown: None,
            replacement: TextField::new(String::new()),
            filled: false,
            scope: None,
        }
    }
}

/// The panel as laid out: the shared dialog in logical pixels and in the
/// window's own, which answer each button stands for, and the replacement
/// box while there is one.
#[derive(Clone, Debug)]
pub struct Placed {
    pub frame: dialog::Placed,
    pub device: dialog::Placed,
    pub answers: Vec<Answer>,
    pub field: Option<Rect>,
}

impl SpellingPanel {
    pub fn is_open(state: &ReviewState) -> bool {
        !matches!(state, ReviewState::Closed)
    }

    /// Syncs panel state with the review: clears the replacement box on a new issue, auto-fills the
    /// first ready suggestion once only if the box is empty,
    /// and drops held state when closed.
    pub fn sync(&mut self, state: &ReviewState, suggestions: &SuggestionState) {
        match state {
            ReviewState::Issue(issue) => {
                let identity = (issue.range(), issue.version());
                if self.shown.as_ref() != Some(&identity) {
                    self.issue = Some(issue.clone());
                    self.shown = Some(identity);
                    self.replacement = TextField::new(String::new());
                    self.filled = false;
                }
                if let SuggestionState::Ready(words) = suggestions {
                    if !self.filled && self.replacement.text().is_empty() {
                        if let Some(first) = words.first() {
                            self.replacement = TextField::new(first.clone());
                        }
                        self.filled = true;
                    }
                }
            }
            ReviewState::Closed => *self = Self::default(),
            ReviewState::Working | ReviewState::Complete | ReviewState::Failed(_) => {
                self.issue = None;
                self.shown = None;
            }
        }
    }

    /// The answers the panel offers now, in the order they stand, the one
    /// Enter gives last.
    pub fn answers(state: &ReviewState, suggestions: &SuggestionState) -> Vec<Answer> {
        match state {
            ReviewState::Closed => Vec::new(),
            ReviewState::Working => vec![Answer::Cancel],
            ReviewState::Issue(_) => {
                let mut answers = vec![Answer::Cancel];
                if *suggestions == SuggestionState::NotRequested {
                    answers.push(Answer::Suggest);
                }
                answers.extend([Answer::Ignore, Answer::Next, Answer::Apply]);
                answers
            }
            ReviewState::Complete => vec![Answer::Close],
            ReviewState::Failed(_) => vec![Answer::Cancel, Answer::ReviewAgain],
        }
    }

    pub fn answer_enabled(&self, answer: Answer) -> bool {
        answer != Answer::Apply || !self.replacement.text().is_empty()
    }

    pub fn key_answer(&self, state: &ReviewState, key: Key) -> Option<Answer> {
        match (state, key) {
            (ReviewState::Closed, _) => None,
            (ReviewState::Complete, Key::Escape | Key::Enter) => Some(Answer::Close),
            (_, Key::Escape) => Some(Answer::Cancel),
            (ReviewState::Issue(_), Key::Enter) => {
                self.answer_enabled(Answer::Apply).then_some(Answer::Apply)
            }
            (ReviewState::Failed(_), Key::Enter) => Some(Answer::ReviewAgain),
            _ => None,
        }
    }

    fn place(&self) -> &'static str {
        if self.scope.as_ref().is_some_and(|(_, selection)| *selection) {
            crate::messages::text("In the selection only.")
        } else {
            crate::messages::text("In the whole file.")
        }
    }

    pub fn words(&self, app: &App) -> (String, String) {
        let place = self.place();
        match app.spelling_state() {
            ReviewState::Closed => (String::new(), String::new()),
            ReviewState::Working => (
                crate::messages::text("Checking English spelling…").to_owned(),
                place.to_owned(),
            ),
            ReviewState::Issue(issue) => {
                let word: String = if issue.word().chars().count() > WORD_SHOWN {
                    issue.word().chars().take(WORD_SHOWN).chain(['…']).collect()
                } else {
                    issue.word().to_owned()
                };
                let suggestions = match app.spelling_suggestions() {
                    SuggestionState::NotRequested => {
                        crate::messages::text("Type a replacement, or ask for suggestions.")
                            .to_owned()
                    }
                    SuggestionState::Working => {
                        crate::messages::text("Looking for suggestions…").to_owned()
                    }
                    SuggestionState::Ready(words) if words.is_empty() => {
                        crate::messages::text("There are no suggestions. Type a replacement.")
                            .to_owned()
                    }
                    SuggestionState::Ready(words) => crate::messages::format(
                        "Suggestions: {words}. The first fills an empty box; you can type another replacement.",
                        &[(
                            "words",
                            &words
                                .iter()
                                .take(SUGGESTIONS_SHOWN)
                                .cloned()
                                .collect::<Vec<_>>()
                                .join(", "),
                        )],
                    ),
                };
                (
                    crate::messages::format(
                        "Not in the English word list: “{word}”",
                        &[("word", &word)],
                    ),
                    format!(
                        "{place} {suggestions} {}",
                        crate::messages::text("Next leaves this one, Ignore passes this spelling for the rest of this review, and Apply replaces it and ends the review; one Undo takes it back.")
                    ),
                )
            }
            ReviewState::Complete => (
                crate::messages::text("English spelling review complete").to_owned(),
                place.to_owned(),
            ),
            ReviewState::Failed(_) => (
                crate::messages::text("English spelling could not be checked").to_owned(),
                app.spelling_failure_notice()
                    .map(|notice| notice.render())
                    .unwrap_or_default(),
            ),
        }
    }

    /// Lay the panel out over `window`, in the window's own pixels at
    /// `scale`. None while no review stands.
    pub fn layout(&self, app: &App, text: &Text, window: Rect, scale: i32) -> Option<Placed> {
        let state = app.spelling_state();
        if !Self::is_open(state) {
            return None;
        }
        let answers = Self::answers(state, app.spelling_suggestions());
        let buttons = buttons(&answers);
        let (title, message) = self.words(app);
        let field = matches!(state, ReviewState::Issue(_));
        let mut spec = dialog::Spec::new(&title, &message, &buttons);
        if field {
            spec = spec.content(dialog::Content::exactly(seeddesk_ui::appearance::metric(
                28,
            )));
        }
        let frame = dialog::layout(
            crate::view::logical(window, scale),
            text,
            &spec,
            &dialog::DialogStyle::standard(),
        );
        let device = frame.scaled(scale);
        Some(Placed {
            field: field.then_some(device.content),
            frame,
            device,
            answers,
        })
    }

    /// Paints the panel at logical size (answer states from state);
    /// the caller draws the replacement box into Placed::field with its own field painter.
    pub fn paint(
        &self,
        app: &App,
        canvas: &mut seeddesk_app_drawing::canvas::Canvas,
        text: &Text,
        placed: &Placed,
        state: impl Fn(Answer) -> ButtonState,
    ) {
        let buttons = buttons(&placed.answers);
        let (title, message) = self.words(app);
        let mut spec = dialog::Spec::new(&title, &message, &buttons);
        if placed.field.is_some() {
            spec = spec.content(dialog::Content::exactly(seeddesk_ui::appearance::metric(
                28,
            )));
        }
        dialog::paint(
            canvas,
            text,
            &placed.frame,
            &spec,
            &dialog::DialogStyle::standard(),
            |index| {
                placed
                    .answers
                    .get(index)
                    .map_or(ButtonState::Idle, |answer| {
                        if self.answer_enabled(*answer) {
                            state(*answer)
                        } else {
                            ButtonState::Disabled
                        }
                    })
            },
        );
    }

    /// What stands at a point of the window, in its own pixels.
    pub fn part_at(placed: &Placed, x: f64, y: f64) -> Part {
        if !placed.device.panel.holds(x, y) {
            return Part::Scrim;
        }
        if placed.field.is_some_and(|field| field.holds(x, y)) {
            return Part::Field;
        }
        placed
            .device
            .buttons
            .iter()
            .zip(&placed.answers)
            .find(|(rect, _)| rect.holds(x, y))
            .map_or(Part::Panel, |(_, answer)| Part::Answer(*answer))
    }

    /// What **Point at...** says the replacement box is.
    pub fn field_label(&self) -> String {
        format!(
            "{} {}",
            crate::messages::text("Replace with:"),
            self.replacement.text()
        )
    }
}

fn buttons(answers: &[Answer]) -> Vec<dialog::Button<'static>> {
    let last = answers.len().saturating_sub(1);
    answers
        .iter()
        .enumerate()
        .map(|(index, answer)| {
            if index == last {
                dialog::Button::primary(answer.label())
            } else {
                dialog::Button::plain(answer.label())
            }
        })
        .collect()
}

impl App {
    /// Check the spelling of the whole file, or of the selection alone.
    /// A selection review needs a selection with something in it; an empty
    /// one is never taken to mean the whole file.
    pub fn begin_spelling_review(&mut self, selection: bool) -> bool {
        let Some(tab) = self.active_tab() else {
            return false;
        };
        let scope = if selection {
            match tab.document.selection().filter(|range| !range.is_empty()) {
                Some(range) => range,
                None => return false,
            }
        } else {
            0..tab.document.text().len()
        };
        self.spelling_panel = SpellingPanel::default();
        self.spelling_panel.scope = Some((scope.clone(), selection));
        let started = self.review_spelling(scope);
        self.sync_spelling_panel();
        started
    }

    /// Bring the panel up to date with the review, after every turn of the
    /// window's loop.
    pub fn sync_spelling_panel(&mut self) {
        let state = self.spelling_state().clone();
        let suggestions = self.spelling_suggestions().clone();
        self.spelling_panel.sync(&state, &suggestions);
    }

    /// Carry out one of the panel's answers on the issue it shows. A refused
    /// action leaves the panel and the typed replacement as they were.
    pub fn spelling_answer(&mut self, answer: Answer) {
        let issue = self.spelling_panel.issue.clone();
        match (answer, issue) {
            (Answer::Cancel | Answer::Close, _) => self.cancel_spelling(),
            (Answer::Suggest, Some(issue)) => {
                self.spelling_request_suggestions(&issue);
            }
            (Answer::Ignore, Some(issue)) => {
                self.spelling_ignore(&issue);
            }
            (Answer::Next, Some(issue)) => {
                self.spelling_next(&issue);
            }
            (Answer::Apply, Some(issue)) => {
                let replacement = self.spelling_panel.replacement.text().to_owned();
                if !replacement.is_empty() {
                    self.spelling_correct(&issue, &replacement);
                }
            }
            (Answer::ReviewAgain, _) => {
                let again = self.spelling_panel.scope.clone();
                if let Some((range, selection)) = again {
                    let scope = if selection {
                        range
                    } else {
                        0..self.active_tab().map_or(0, |tab| tab.document.text().len())
                    };
                    self.spelling_panel.scope = Some((scope.clone(), selection));
                    self.review_spelling(scope);
                }
            }
            (Answer::Suggest | Answer::Ignore | Answer::Next | Answer::Apply, None) => {}
        }
        self.sync_spelling_panel();
    }
}
