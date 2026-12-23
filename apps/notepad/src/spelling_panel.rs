//! Modal spelling panel over the window using the shared dialog; keeps the chosen scope and
//! English-only notice visible.
//! Delegates strictly to crate::app::spelling_review actions and retains Issue only while shown.
//! Keeps one size from word to word and while it looks for the next, so its answers stay put.

use std::ops::Range;

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::text::{wrap, Align, Text};
use seeddesk_app_widgets::controls::{self, ButtonStyle, Look};
use seeddesk_app_widgets::dialog::{self, DialogStyle};
use seeddesk_app_widgets::field::Field;
use seeddesk_app_widgets::keys::Key;
use seeddesk_app_widgets::widget::WidgetSource;
use seeddesk_app_widgets::{chip, theme, widget_source};
use seeddesk_ui::ButtonState;

use crate::app::App;
use crate::document::Version;
use crate::field::TextField;
use crate::spelling::{Issue, ReviewState, SuggestionState};

/// How much of an unknown word the panel repeats, which is more than any word has that it has
/// suggestions for.
const WORD_SHOWN: usize = 60;
const SUGGESTIONS_SHOWN: usize = 8;
/// A long word of the kind people write: the panel always has room for suggestions of its length.
const ROOMY_WORD: &str = "recommended";

pub const FORM_DRAW: WidgetSource = widget_source!(Draw);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Cancel,
    Ignore,
    Next,
    Apply,
    ReviewAgain,
}

impl Answer {
    pub fn label(self) -> &'static str {
        crate::messages::text(match self {
            Self::Cancel => "Cancel",
            Self::Ignore => "Ignore",
            Self::Next => "Next",
            Self::Apply => "Apply",
            Self::ReviewAgain => "Review again",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Answer(Answer),
    /// One of the words offered in place of the unknown one.
    Suggestion(usize),
    /// The replacement box.
    Field,
    /// The panel between its controls.
    Panel,
    /// Outside the panel, which a press on does nothing.
    Scrim,
}

/// What bringing the panel up to date with the review changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Changed {
    Nothing,
    /// It asks about another word.
    Issue,
    /// The suggestions for the word it asks about are there.
    Suggestions,
}

pub struct SpellingPanel {
    /// The issue on show, and only while it is shown.
    issue: Option<Issue>,
    /// What stands before and after its word on its line.
    surroundings: (String, String),
    /// What could replace the word, once that was looked up.
    suggestions: Option<Vec<String>>,
    /// What replaces the word. A refused action keeps what was typed.
    pub replacement: TextField,
    /// Whether the review looks in the selection alone, as the person chose it.
    selection: bool,
    /// Whether it has shown a word, and so moved the selection.
    asked: bool,
}

impl Default for SpellingPanel {
    fn default() -> Self {
        Self {
            issue: None,
            surroundings: Default::default(),
            suggestions: None,
            replacement: TextField::new(String::new()),
            selection: false,
            asked: false,
        }
    }
}

/// The panel as laid out: the shared dialog in logical pixels, everything else in the window's
/// own.
#[derive(Clone, Debug)]
pub struct Placed {
    pub frame: dialog::Placed,
    pub device: dialog::Placed,
    /// Which answer each button stands for.
    pub answers: Vec<Answer>,
    /// The replacement box while it takes typing.
    pub field: Option<Rect>,
    /// What stands in the panel between its words and its answers.
    pub form: Option<Form>,
    /// The suggestions that have room, in their order.
    pub suggestions: Vec<Rect>,
}

#[derive(Clone, Copy, Debug)]
pub struct Form {
    /// The line the word stands in.
    pub context: Rect,
    pub field: Rect,
    /// The room kept for the suggestions, whether they are there yet or not.
    pub suggestions: Rect,
}

impl SpellingPanel {
    pub fn is_open(state: &ReviewState) -> bool {
        !matches!(state, ReviewState::Closed)
    }

    /// Syncs panel state with the review: clears the replacement box on a new issue and puts the
    /// first suggestion into it if it is still empty when they arrive.
    pub fn sync(&mut self, state: &ReviewState, suggestions: &SuggestionState) -> Changed {
        let ReviewState::Issue(issue) = state else {
            self.issue = None;
            self.suggestions = None;
            return Changed::Nothing;
        };
        if self.question() != Some((issue.range(), issue.version())) {
            self.issue = Some(issue.clone());
            self.surroundings = issue.surroundings();
            self.suggestions = None;
            self.replacement = TextField::new(String::new());
            self.asked = true;
            return Changed::Issue;
        }
        match suggestions {
            SuggestionState::Ready(words) if self.suggestions.is_none() => {
                let words: Vec<_> = words.iter().take(SUGGESTIONS_SHOWN).cloned().collect();
                if let Some(first) = words.first().filter(|_| self.replacement.text().is_empty()) {
                    self.replacement = TextField::new(first.clone());
                }
                self.suggestions = Some(words);
                Changed::Suggestions
            }
            _ => Changed::Nothing,
        }
    }

    /// The place and document version of the word it asks about.
    pub fn question(&self) -> Option<(Range<usize>, Version)> {
        self.issue
            .as_ref()
            .map(|issue| (issue.range(), issue.version()))
    }

    fn suggested(&self) -> &[String] {
        self.suggestions.as_deref().unwrap_or_default()
    }

    /// Put a suggestion into the replacement box.
    pub fn take_suggestion(&mut self, index: usize) {
        if let Some(word) = self.suggested().get(index).cloned() {
            self.replacement = TextField::new(word);
        }
    }

    /// Put the suggestion after or before the one in the box there instead, round to the other
    /// end.
    pub fn step_suggestion(&mut self, forward: bool) {
        let words = self.suggested();
        let Some(last) = words.len().checked_sub(1) else {
            return;
        };
        let at = words
            .iter()
            .position(|word| word == self.replacement.text());
        self.take_suggestion(match (at, forward) {
            (Some(at), true) if at < last => at + 1,
            (Some(at), false) if at > 0 => at - 1,
            (_, true) => 0,
            (_, false) => last,
        });
    }

    /// The answers the panel offers now, in the order they stand, the one
    /// Enter gives last.
    pub fn answers(state: &ReviewState) -> Vec<Answer> {
        match state {
            ReviewState::Closed | ReviewState::Complete => Vec::new(),
            ReviewState::Working | ReviewState::Issue(_) => {
                vec![Answer::Cancel, Answer::Ignore, Answer::Next, Answer::Apply]
            }
            ReviewState::Failed(_) => vec![Answer::Cancel, Answer::ReviewAgain],
        }
    }

    pub fn answer_enabled(&self, answer: Answer) -> bool {
        match answer {
            Answer::Cancel | Answer::ReviewAgain => true,
            Answer::Ignore | Answer::Next => self.issue.is_some(),
            Answer::Apply => self
                .issue
                .as_ref()
                .is_some_and(|issue| issue.accepts(self.replacement.text())),
        }
    }

    pub fn key_answer(&self, state: &ReviewState, key: Key) -> Option<Answer> {
        match (state, key) {
            (ReviewState::Closed | ReviewState::Complete, _) => None,
            (_, Key::Escape) => Some(Answer::Cancel),
            (ReviewState::Issue(_), Key::Enter) => {
                self.answer_enabled(Answer::Apply).then_some(Answer::Apply)
            }
            (ReviewState::Failed(_), Key::Enter) => Some(Answer::ReviewAgain),
            _ => None,
        }
    }

    fn place(&self) -> &'static str {
        if self.selection {
            crate::messages::text("In the selection only.")
        } else {
            crate::messages::text("In the whole file.")
        }
    }

    pub fn words(&self, app: &App) -> (String, String) {
        let place = self.place();
        let guidance = crate::messages::text("Apply replaces this word and goes on to the next, Next leaves it, and Ignore passes this spelling for the rest of this review. Click a suggestion, or press Up or Down, to put it in the box. Each Undo takes back one replacement.");
        match app.spelling_state() {
            ReviewState::Closed | ReviewState::Complete => (String::new(), String::new()),
            ReviewState::Working => (
                crate::messages::text("Checking English spelling…").to_owned(),
                format!("{place} {guidance}"),
            ),
            ReviewState::Issue(issue) => {
                let word = shown(issue);
                (
                    crate::messages::format(
                        "Not in the English word list: “{word}”",
                        &[("word", &word)],
                    ),
                    format!("{place} {guidance}"),
                )
            }
            ReviewState::Failed(_) => (
                crate::messages::text("English spelling could not be checked").to_owned(),
                app.spelling_failure_notice()
                    .map(|notice| notice.render())
                    .unwrap_or_default(),
            ),
        }
    }

    /// What the room for the suggestions says while there are none in it.
    fn suggestion_words(&self) -> &'static str {
        match (&self.issue, &self.suggestions) {
            (Some(_), None) => crate::messages::text("Looking for suggestions…"),
            (Some(_), Some(words)) if words.is_empty() => {
                crate::messages::text("There are no suggestions. Type a replacement.")
            }
            _ => "",
        }
    }

    /// How tall the rows for the suggestions are: enough for all of them whichever they turn out
    /// to be, since none is more than two letters longer than the word.
    fn suggestion_room(&self, text: &Text, width: i32) -> i32 {
        let style = suggestion_style();
        let longest = self.issue.as_ref().map_or(0, |issue| {
            text.measure(&shown(issue), style.label_size)
                + 2 * text
                    .measure("W", style.label_size)
                    .max(text.measure("m", style.label_size))
        });
        let each = longest.max(text.measure(ROOMY_WORD, style.label_size)) + 2 * style.label_inset;
        flow(Rect::new(0, 0, width, 0), [each; SUGGESTIONS_SHOWN])
            .last()
            .map_or(0, |area| area.bottom())
    }

    /// Lay the panel out over `window`, in the window's own pixels at
    /// `scale`. None while no review stands.
    pub fn layout(&self, app: &App, text: &Text, window: Rect, scale: i32) -> Option<Placed> {
        let state = app.spelling_state();
        let answers = Self::answers(state);
        if answers.is_empty() {
            return None;
        }
        let buttons = buttons(&answers);
        let (title, message) = self.words(app);
        let style = DialogStyle::standard();
        let width = crate::view::answers_width(&buttons, text);
        let window = crate::view::logical(window, scale);
        let mut spec = dialog::Spec::new(&title, &message, &buttons).width(width);
        let (line, box_height) = (style.line_height + 4, theme::button_height());
        let above = line + style.gap + box_height + style.gap;
        let form = !matches!(state, ReviewState::Failed(_));
        if form {
            let room = self.suggestion_room(text, dialog::content_width(window, width, &style));
            spec = spec.content(dialog::Content::between(above + box_height, above + room));
        }
        let frame = dialog::layout(window, text, &spec, &style);
        let up = |rect: Rect| {
            Rect::new(
                rect.x * scale,
                rect.y * scale,
                rect.width * scale,
                rect.height * scale,
            )
        };
        let mut suggestions = Vec::new();
        let form = form.then(|| {
            let (context, rest) = frame.content.split_top(line);
            let (_, rest) = rest.split_top(style.gap);
            let (field, rest) = rest.split_top(box_height);
            let (_, rest) = rest.split_top(style.gap);
            let chip = suggestion_style();
            let widths = self
                .suggested()
                .iter()
                .map(|word| text.measure(word, chip.label_size) + 2 * chip.label_inset);
            suggestions = flow(rest, widths)
                .into_iter()
                .take_while(|area| area.bottom() <= rest.bottom())
                .map(up)
                .collect();
            Form {
                context: up(context),
                field: up(field),
                suggestions: up(rest),
            }
        });
        Some(Placed {
            field: form.filter(|_| self.issue.is_some()).map(|form| form.field),
            device: frame.scaled(scale),
            frame,
            answers,
            form,
            suggestions,
        })
    }

    /// The word with as much of its line around it as `width` holds, the same on both sides
    /// unless one of them needs less.
    fn context(&self, text: &Text, width: i32) -> [String; 3] {
        let Some(issue) = &self.issue else {
            return Default::default();
        };
        let size = theme::text_size();
        let (before, after) = &self.surroundings;
        let word = text.ellipsize(&shown(issue), size, width);
        let room = width - text.measure(&word, size);
        let before = text.ellipsize_start(
            before,
            size,
            (room / 2).max(room - text.measure(after, size)),
        );
        let after = text.ellipsize(after, size, room - text.measure(&before, size));
        [before, word, after]
    }

    /// Paints the panel at logical size (states of answers and suggestions from state);
    /// the caller draws the replacement box into Placed::field with its own field painter.
    pub fn paint(
        &self,
        app: &App,
        canvas: &mut Canvas,
        text: &Text,
        placed: &Placed,
        scale: i32,
        state: impl Fn(Part, bool) -> ButtonState,
    ) {
        let buttons = buttons(&placed.answers);
        let (title, message) = self.words(app);
        dialog::paint(
            canvas,
            text,
            &placed.frame,
            &dialog::Spec::new(&title, &message, &buttons),
            &DialogStyle::standard(),
            |index| {
                placed
                    .answers
                    .get(index)
                    .map_or(ButtonState::Idle, |answer| {
                        state(Part::Answer(*answer), self.answer_enabled(*answer))
                    })
            },
        );
        let Some(form) = &placed.form else {
            return;
        };
        let size = theme::text_size();
        let mut rest = crate::view::logical(form.context, scale);
        for (index, words) in self.context(text, rest.width).iter().enumerate() {
            let (piece, after) = rest.split_left(text.measure(words, size));
            rest = after;
            let ink = if index == 1 {
                canvas.fill(piece, theme::field_selection());
                theme::role_text_strong()
            } else {
                theme::role_text()
            };
            text.draw_in(canvas, piece, Align::Left, words, size, ink);
        }
        if placed.field.is_none() {
            let area = crate::view::logical(form.field, scale);
            let content = crate::view::field_area(area);
            controls::field_box(canvas, text, area, content, &Field::default(), false, "");
        }
        let style = suggestion_style();
        for (index, (area, word)) in placed.suggestions.iter().zip(self.suggested()).enumerate() {
            controls::button(
                canvas,
                text,
                crate::view::logical(*area, scale),
                word,
                &style,
                state(Part::Suggestion(index), true),
            );
        }
        let area = crate::view::logical(form.suggestions, scale);
        let line = DialogStyle::standard().line_height;
        for (row, words) in (0..).zip(wrap(text, self.suggestion_words(), area.width, size)) {
            let place = Rect::new(area.x, area.y + row * line, area.width, line);
            if place.bottom() <= area.bottom() {
                text.draw_in(
                    canvas,
                    place,
                    Align::Left,
                    &words,
                    size,
                    theme::role_text_muted(),
                );
            }
        }
    }

    /// What **Point at...** and a screen reader are told stands between the panel's words and
    /// its answers besides the replacement box: its words, its place, and whether it is pressed.
    pub fn described(&self, placed: &Placed, x: f64, y: f64) -> Option<(String, Rect, bool)> {
        let form = placed.form?;
        if let Part::Suggestion(index) = Self::part_at(placed, x, y) {
            return Some((
                self.suggested().get(index)?.clone(),
                *placed.suggestions.get(index)?,
                true,
            ));
        }
        let (words, area) = if form.context.holds(x, y) {
            let issue = self.issue.as_ref()?;
            let (before, after) = &self.surroundings;
            (format!("{before}{}{after}", shown(issue)), form.context)
        } else if form.suggestions.holds(x, y) {
            (self.suggestion_words().to_owned(), form.suggestions)
        } else {
            return None;
        };
        (!words.is_empty()).then_some((words, area, false))
    }

    /// What stands at a point of the window, in its own pixels.
    pub fn part_at(placed: &Placed, x: f64, y: f64) -> Part {
        if !placed.device.panel.holds(x, y) {
            return Part::Scrim;
        }
        if placed.field.is_some_and(|field| field.holds(x, y)) {
            return Part::Field;
        }
        if let Some(index) = placed.suggestions.iter().position(|area| area.holds(x, y)) {
            return Part::Suggestion(index);
        }
        // While the next word is looked for, a press is on no answer but Cancel: it was not made
        // for the word that then turns up under it.
        let waiting = placed.form.is_some() && placed.field.is_none();
        placed
            .device
            .buttons
            .iter()
            .zip(&placed.answers)
            .find(|(rect, _)| rect.holds(x, y))
            .map(|(_, answer)| *answer)
            .filter(|answer| !waiting || *answer == Answer::Cancel)
            .map_or(Part::Panel, Part::Answer)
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

fn shown(issue: &Issue) -> String {
    let mut letters = issue.word().chars();
    let mut word: String = letters.by_ref().take(WORD_SHOWN).collect();
    if letters.next().is_some() {
        word.push('…');
    }
    word
}

fn suggestion_style() -> ButtonStyle {
    ButtonStyle {
        label_inset: theme::button_padding(),
        ..ButtonStyle::standard(Look::Plain)
    }
}

fn flow(area: Rect, widths: impl IntoIterator<Item = i32>) -> Vec<Rect> {
    chip::flow(area, widths, theme::button_height(), theme::role_gap())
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
        self.spelling_panel = SpellingPanel {
            selection,
            ..SpellingPanel::default()
        };
        let started = self.review_spelling(scope);
        self.sync_spelling_panel();
        started
    }

    /// Bring the panel up to date with the review, after every turn of the
    /// window's loop: a word just found is shown in the editor and its suggestions are looked up,
    /// and a review that found nothing more ends.
    pub fn sync_spelling_panel(&mut self) {
        let state = self.spelling_state().clone();
        match state {
            ReviewState::Closed => {
                self.spelling_panel = SpellingPanel::default();
                return;
            }
            ReviewState::Complete => {
                let panel = std::mem::take(&mut self.spelling_panel);
                self.finish_spelling_review(panel.selection && panel.asked);
                return;
            }
            _ => {}
        }
        let suggestions = self.spelling_suggestions().clone();
        let changed = self.spelling_panel.sync(&state, &suggestions);
        if changed != Changed::Nothing {
            self.forget_spelling_press(changed);
        }
        if let (Changed::Issue, ReviewState::Issue(issue)) = (changed, &state) {
            self.show_spelling_issue(issue.range());
            self.spelling_request_suggestions(issue);
        }
    }

    /// Carry out one of the panel's answers on the issue it shows. A refused
    /// action leaves the panel and the typed replacement as they were.
    pub fn spelling_answer(&mut self, answer: Answer) {
        let issue = self.spelling_panel.issue.clone();
        match (answer, issue) {
            (Answer::Cancel, _) => self.cancel_spelling(),
            (Answer::Ignore, Some(issue)) => {
                self.spelling_ignore(&issue);
            }
            (Answer::Next, Some(issue)) => {
                self.spelling_next(&issue);
            }
            (Answer::Apply, Some(issue)) => {
                let replacement = self.spelling_panel.replacement.text().to_owned();
                self.spelling_correct(&issue, &replacement);
            }
            (Answer::ReviewAgain, _) => {
                if let Some(scope) = self.spelling_scope() {
                    self.review_spelling(scope);
                }
            }
            (Answer::Ignore | Answer::Next | Answer::Apply, None) => {}
        }
        self.sync_spelling_panel();
    }
}
