//! Modal unsaved-work and recovery prompt drawn via `dialog`: **Don't save** sits opposite **Save**
//! (initial focus) so an unthinking Enter never discards work. Escape or clicking the dimmed
//! backdrop cancels; Tab/arrows move focus.

use seeddesk_ui::{ButtonInteraction, ButtonState, TextFieldModifiers};

use crate::canvas::Canvas;
use crate::controls::Look;
use crate::dialog::{self, Button, DialogStyle, Placed, Spec};
use crate::geom::Rect;
use crate::keys::Key;
use crate::text::Text;
use crate::widget::{Hierarchy, WidgetSource};
use crate::widget_source;

pub const QUESTION_DEFINITION: WidgetSource = widget_source!(Definition);

pub const QUESTION_ANSWER: WidgetSource = widget_source!(Action);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsaved {
    Save,
    Discard,
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovered {
    Recover,
    Discard,
    /// Leave it for the next time the app starts.
    Later,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice<A> {
    pub answer: A,
    pub label: String,
    pub look: Look,
}

impl<A> Choice<A> {
    pub fn new(answer: A, label: impl Into<String>, look: Look) -> Self {
        Self {
            answer,
            label: label.into(),
            look,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome<A> {
    Nothing,
    Changed,
    Answered(A),
}

#[derive(Clone, Debug)]
pub struct Question<A> {
    title: String,
    owned: Option<OwnedQuestion>,
    language: crate::regional::Language,
    message: String,
    choices: Vec<Choice<A>>,
    cancel: usize,
    focused: usize,
    style: DialogStyle,
    width: i32,
    pointer: Option<(i32, i32)>,
    press: ButtonInteraction<usize>,
    placed: Option<Placed>,
}

/// The semantic context retained for common questions; document values stay opaque.
#[derive(Clone, Debug)]
enum OwnedQuestion {
    Save {
        name: String,
        noun: String,
        leaving: Leaving,
    },
    Settings {
        what: String,
        then: String,
    },
    /// The same while only a page is left and the window stays open.
    SettingsPage {
        what: String,
    },
    Recover {
        app: String,
        name: String,
        when: String,
    },
}
impl OwnedQuestion {
    fn words(&self) -> (String, String, Vec<&'static str>) {
        use crate::localization::{format_with_detail, text};
        let labels = || vec![text("Don't save"), text("Cancel"), text("Save")];
        match self {
            Self::Save {
                name,
                noun,
                leaving,
            } => (
                crate::localization::format_with_detail(
                    "question.title",
                    &[("name", name)],
                    "Save changes?",
                    name,
                ),
                leaving.without_saving(noun),
                labels(),
            ),
            Self::Settings { what, then } => (
                text("Save changes?").into(),
                // what and then are English-only phrases; other languages use a fixed sentence.
                if crate::regional::preferences().language != crate::regional::Language::English {
                    text("question.settings.close").into()
                } else {
                    format_with_detail(
                        "question.settings.context",
                        &[("what", what), ("then", then)],
                        "question.settings.close",
                        &std::format!("{what}\n{then}"),
                    )
                },
                labels(),
            ),
            Self::SettingsPage { what } => {
                (text("Save changes?").into(), leaving_page(what), labels())
            }
            Self::Recover { app, name, when } => (
                text("Recover unsaved work?").into(),
                format_with_detail(
                    "question.recovery",
                    &[("app", app), ("name", name), ("when", when)],
                    "question.recovery.detail",
                    &std::format!("{app}\n{name}\n{when}"),
                ),
                vec![text("Discard"), text("Not now"), text("Recover")],
            ),
        }
    }
}

/// `what` is an English-only phrase; other languages use a fixed sentence.
fn leaving_page(what: &str) -> String {
    use crate::localization::{format_with_detail, text};
    if crate::regional::preferences().language != crate::regional::Language::English {
        return text("question.settings.leave").into();
    }
    format_with_detail(
        "question.settings.context",
        &[("what", what), ("then", "you leave this page")],
        "question.settings.leave",
        what,
    )
}

impl<A: Copy> Question<A> {
    /// Initial focus picks the first `Look::Primary` choice, or `cancel` if none. Panics if
    /// `choices` is empty or `cancel` is out of bounds.
    #[must_use]
    pub fn new(
        title: impl Into<String>,
        message: impl Into<String>,
        choices: Vec<Choice<A>>,
        cancel: usize,
    ) -> Self {
        assert!(
            cancel < choices.len(),
            "a question needs a way to cancel it"
        );
        let focused = choices
            .iter()
            .position(|choice| choice.look == Look::Primary)
            .unwrap_or(cancel);
        Self {
            title: title.into(),
            owned: None,
            language: crate::regional::preferences().language,
            message: message.into(),
            choices,
            cancel,
            focused,
            style: DialogStyle::standard(),
            width: dialog::standard_width(),
            pointer: None,
            press: ButtonInteraction::new(),
            placed: None,
        }
    }

    /// Change an app-owned question's words while retaining its answers, focus,
    /// cancellation and in-flight press. The caller lays it out again afterwards.
    pub fn reword(
        &mut self,
        title: impl Into<String>,
        message: impl Into<String>,
        labels: &[&str],
    ) -> bool {
        self.owned = None;
        self.replace_words(title.into(), message.into(), labels)
    }
    fn replace_words(&mut self, title: String, message: String, labels: &[&str]) -> bool {
        assert_eq!(
            labels.len(),
            self.choices.len(),
            "rewording keeps every answer"
        );
        let changed = self.title != title
            || self.message != message
            || self
                .choices
                .iter()
                .zip(labels)
                .any(|(choice, label)| choice.label != *label);
        if changed {
            self.title = title;
            self.message = message;
            for (choice, label) in self.choices.iter_mut().zip(labels) {
                choice.label = (*label).into();
            }
            self.placed = None;
        }
        changed
    }
    pub fn refresh_language(&mut self) -> bool {
        let language = crate::regional::preferences().language;
        if self.language == language {
            return false;
        }
        self.language = language;
        let Some(owned) = &self.owned else {
            return false;
        };
        let (title, message, labels) = owned.words();
        self.replace_words(title, message, &labels)
    }
    pub fn refresh_recovery_app(&mut self, app: &str) -> bool {
        let Some(OwnedQuestion::Recover { app: current, .. }) = &mut self.owned else {
            return false;
        };
        if current == app {
            return false;
        }
        *current = app.into();
        let (title, message, labels) = self.owned.as_ref().expect("recovery context").words();
        self.replace_words(title, message, &labels)
    }
    pub fn refresh_settings_context(&mut self, what: &str) -> bool {
        let Some(
            OwnedQuestion::Settings { what: current, .. }
            | OwnedQuestion::SettingsPage { what: current },
        ) = &mut self.owned
        else {
            return false;
        };
        *current = what.into();
        let (title, message, labels) = self.owned.as_ref().expect("settings context").words();
        self.language = crate::regional::preferences().language;
        self.replace_words(title, message, &labels)
    }
    fn owned(mut self, owned: OwnedQuestion) -> Self {
        let (title, message, labels) = owned.words();
        self.replace_words(title, message, &labels);
        self.owned = Some(owned);
        self
    }

    #[must_use]
    pub fn initially_focused(mut self, index: usize) -> Self {
        assert!(index < self.choices.len(), "initial focus needs an answer");
        self.focused = index;
        self
    }

    #[must_use]
    pub fn styled(mut self, style: DialogStyle) -> Self {
        self.style = style;
        self
    }

    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    #[must_use]
    pub fn choices(&self) -> &[Choice<A>] {
        &self.choices
    }

    #[must_use]
    pub const fn focused(&self) -> usize {
        self.focused
    }

    #[must_use]
    pub fn cancelling(&self) -> A {
        self.choices[self.cancel].answer
    }

    pub fn commands(&self) -> crate::commands::Table<usize> {
        use crate::commands::{Command, Shortcut, Table};
        use crate::icon::Common;
        Table::new(self.choices.iter().enumerate().map(|(index, choice)| {
            let icon = match choice.look {
                Look::Primary => Common::Command(crate::icon::CommandIcon::Check),
                Look::Danger => Common::Delete,
                _ => Common::Close,
            };
            let mut entry = Command::new(index, &choice.label, icon);
            entry.group.clone_from(&self.title);
            if index == self.focused {
                entry
                    .shortcuts
                    .push(Shortcut::named(Key::Enter).any_modifiers());
            }
            if index == self.cancel {
                entry
                    .shortcuts
                    .push(Shortcut::named(Key::Escape).any_modifiers());
            }
            entry
        }))
    }

    pub fn command(&self, index: usize) -> Outcome<A> {
        self.choices
            .get(index)
            .map_or(Outcome::Nothing, |choice| Outcome::Answered(choice.answer))
    }

    fn buttons(&self) -> Vec<Button<'_>> {
        self.choices
            .iter()
            .map(|choice| Button::new(&choice.label, choice.look))
            .collect()
    }

    pub fn with_spec<R>(&self, with: impl FnOnce(&Spec<'_>) -> R) -> R {
        let buttons = self.buttons();
        let spec = Spec::new(&self.title, &self.message, &buttons)
            .width(self.width)
            .focused(Some(self.focused));
        with(&spec)
    }

    /// Work out where the question stands in `window`, remember it, and
    /// answer it. Painting, pressing and **Point at...** all read this.
    pub fn lay_out(&mut self, window: Rect, text: &Text) -> &Placed {
        self.refresh_language();
        let placed = self.with_spec(|spec| dialog::layout(window, text, spec, &self.style));
        self.placed.insert(placed)
    }

    #[must_use]
    pub const fn placed(&self) -> Option<&Placed> {
        self.placed.as_ref()
    }

    fn answer_at(&self, at: Option<(i32, i32)>) -> Option<usize> {
        let (x, y) = at?;
        self.placed.as_ref()?.button_at(f64::from(x), f64::from(y))
    }

    #[must_use]
    pub fn hovered(&self) -> Option<usize> {
        self.answer_at(self.pointer)
    }

    pub fn pointer_moved(&mut self, at: Option<(i32, i32)>) -> bool {
        let before = self.hovered();
        self.pointer = at;
        before != self.hovered()
    }

    /// The pointer's button went down. A question takes every press: nothing
    /// behind it can be reached while it stands.
    pub fn press(&mut self) -> bool {
        let target = self.hovered();
        self.press.press(target)
    }

    /// The button came up. A press begun and ended on one answer gives it;
    /// one on the dimmed window behind gives the cancelling answer.
    pub fn release(&mut self) -> Outcome<A> {
        let target = self.hovered();
        if let Some(index) = self.press.release(target.as_ref()) {
            return Outcome::Answered(self.choices[index].answer);
        }
        let behind = self.pointer.is_some_and(|(x, y)| {
            self.placed
                .as_ref()
                .is_some_and(|placed| !placed.holds(f64::from(x), f64::from(y)))
        });
        if behind {
            Outcome::Answered(self.cancelling())
        } else {
            Outcome::Changed
        }
    }

    /// One key, while the question stands: it takes every key.
    pub fn key(&mut self, key: Key, modifiers: TextFieldModifiers) -> Outcome<A> {
        let press = crate::keys::KeyPress {
            named: Some(key),
            letter: None,
            text: None,
            modifiers,
        };
        if let Some(entry) = self.commands().matching_press(&press) {
            return self.command(entry.action);
        }
        let count = self.choices.len();
        let step = |from: usize, forward: bool| {
            if forward {
                (from + 1) % count
            } else {
                (from + count - 1) % count
            }
        };
        let moved = match key {
            Key::Tab => step(self.focused, !modifiers.shift),
            Key::Right => step(self.focused, true),
            Key::Left => step(self.focused, false),
            _ => return Outcome::Nothing,
        };
        self.focused = moved;
        Outcome::Changed
    }

    #[must_use]
    pub fn state(&self, index: usize) -> ButtonState {
        self.press.state(&index, self.hovered().as_ref(), true)
    }

    pub fn paint(&self, canvas: &mut Canvas, text: &Text) {
        let Some(placed) = &self.placed else {
            return;
        };
        self.with_spec(|spec| {
            dialog::paint(canvas, text, placed, spec, &self.style, |index| {
                self.state(index)
            });
        });
    }

    /// What **Point at...** says about the question at one point, which is
    /// all of it: the question has nothing of the window's own on it.
    pub fn inspect(&self, hierarchy: &mut Hierarchy, x: f64, y: f64) -> bool {
        let Some(placed) = &self.placed else {
            return false;
        };
        self.with_spec(|spec| {
            dialog::inspect(
                hierarchy,
                placed,
                spec,
                x,
                y,
                &[
                    dialog::DIALOG_DRAW,
                    dialog::DIALOG_DEFINITION,
                    QUESTION_DEFINITION,
                ],
                &[QUESTION_ANSWER],
            );
        });
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leaving {
    Closing,
    ClosingTab,
    StartingNew,
    OpeningAnother,
    Recovering,
}

impl Leaving {
    fn without_saving(self, noun: &str) -> String {
        use crate::localization::{format_with_detail, text};
        // The caller's noun is English; other languages name a document.
        let noun = if crate::regional::preferences().language != crate::regional::Language::English
        {
            text("document")
        } else {
            noun
        };
        match self {
            Self::Closing => text("question.close").into(),
            Self::ClosingTab => text("question.tab").into(),
            Self::StartingNew => {
                format_with_detail("question.new", &[("noun", noun)], "question.close", noun)
            }
            Self::OpeningAnother => {
                format_with_detail("question.open", &[("noun", noun)], "question.close", noun)
            }
            Self::Recovering => format_with_detail(
                "question.recover",
                &[("noun", noun)],
                "question.close",
                noun,
            ),
        }
    }
}

impl Question<Unsaved> {
    /// **Save changes to “name”?** — what a document's window asks before
    /// `leaving` lets go of changes nobody saved. `noun` is what one of this
    /// app's documents is called: picture, scene, project.
    #[must_use]
    pub fn save_changes(name: &str, noun: &str, leaving: Leaving) -> Self {
        Self::new(
            crate::localization::format_with_detail(
                "question.title",
                &[("name", name)],
                "Save changes?",
                name,
            ),
            leaving.without_saving(noun),
            vec![
                Choice::new(
                    Unsaved::Discard,
                    crate::localization::text("Don't save"),
                    Look::Danger,
                ),
                Choice::new(
                    Unsaved::Cancel,
                    crate::localization::text("Cancel"),
                    Look::Plain,
                ),
                Choice::new(
                    Unsaved::Save,
                    crate::localization::text("Save"),
                    Look::Primary,
                ),
            ],
            1,
        )
        .owned(OwnedQuestion::Save {
            name: name.into(),
            noun: noun.into(),
            leaving,
        })
    }

    /// **Save changes?** about a form of settings rather than a document:
    /// `what` names the settings — `the playback settings` — and `then`
    /// says what is about to happen — `the window closes`.
    #[must_use]
    pub fn save_settings(what: &str, then: &str) -> Self {
        Self::new(
            crate::localization::text("Save changes?"),
            crate::localization::format_with_detail(
                "question.settings.context",
                &[("what", what), ("then", then)],
                "question.settings.close",
                &std::format!("{what}\n{then}"),
            ),
            vec![
                Choice::new(
                    Unsaved::Discard,
                    crate::localization::text("Don't save"),
                    Look::Danger,
                ),
                Choice::new(
                    Unsaved::Cancel,
                    crate::localization::text("Cancel"),
                    Look::Plain,
                ),
                Choice::new(
                    Unsaved::Save,
                    crate::localization::text("Save"),
                    Look::Primary,
                ),
            ],
            1,
        )
        .owned(OwnedQuestion::Settings {
            what: what.into(),
            then: then.into(),
        })
    }
    pub fn save_settings_closing(what: &str) -> Self {
        Self::save_settings(what, "the window closes")
    }

    /// The same when only the page holding the settings is left: the window, and what its other
    /// pages hold, stays.
    #[must_use]
    pub fn save_settings_leaving(what: &str) -> Self {
        Self::save_settings_closing(what).owned(OwnedQuestion::SettingsPage { what: what.into() })
    }
}

impl Question<Recovered> {
    #[must_use]
    pub fn recover(app: &str, name: &str, when: &str) -> Self {
        Self::new(
            crate::localization::text("Recover unsaved work?"),
            crate::localization::format_with_detail(
                "question.recovery",
                &[("app", app), ("name", name), ("when", when)],
                "question.recovery.detail",
                &std::format!("{app}\n{name}\n{when}"),
            ),
            vec![
                Choice::new(
                    Recovered::Discard,
                    crate::localization::text("Discard"),
                    Look::Danger,
                ),
                Choice::new(
                    Recovered::Later,
                    crate::localization::text("Not now"),
                    Look::Plain,
                ),
                Choice::new(
                    Recovered::Recover,
                    crate::localization::text("Recover"),
                    Look::Primary,
                ),
            ],
            1,
        )
        .owned(OwnedQuestion::Recover {
            app: app.into(),
            name: name.into(),
            when: when.into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Choice, Leaving, Outcome, Question, Recovered, Unsaved};
    use crate::controls::Look;
    use crate::geom::Rect;
    use crate::keys::Key;
    use crate::text::Text;
    use crate::widget::Hierarchy;
    use seeddesk_ui::{ButtonState, TextFieldModifiers};

    const WINDOW: Rect = Rect::new(0, 0, 900, 640);

    fn text() -> Text {
        Text::new().expect("the compiled-in font parses")
    }

    fn plain() -> TextFieldModifiers {
        TextFieldModifiers::default()
    }

    #[test]
    fn initial_focus_can_choose_a_danger_answer_without_changing_cancel() {
        let mut question = Question::new(
            "End?",
            "Work will be lost",
            vec![
                Choice::new(0, "End task", Look::Danger),
                Choice::new(1, "Force end", Look::Danger),
                Choice::new(2, "Cancel", Look::Plain),
            ],
            2,
        )
        .initially_focused(0);
        assert_eq!(
            question.key(Key::Enter, TextFieldModifiers::default()),
            Outcome::Answered(0)
        );
        assert_eq!(
            question.key(Key::Tab, TextFieldModifiers::default()),
            Outcome::Changed
        );
        assert_eq!(
            question.key(Key::Enter, TextFieldModifiers::default()),
            Outcome::Answered(1)
        );
        assert_eq!(
            question.key(Key::Escape, TextFieldModifiers::default()),
            Outcome::Answered(2)
        );
    }

    #[test]
    fn the_table_names_answers_and_tracks_the_answer_that_has_the_keys() {
        let mut question = Question::save_changes("notes", "text", Leaving::Closing);
        let press = |key| crate::keys::KeyPress {
            named: Some(key),
            letter: None,
            text: None,
            modifiers: TextFieldModifiers {
                control: true,
                shift: true,
                alt: true,
                logo: true,
            },
        };
        let table = question.commands();
        assert_eq!(table.get(2).unwrap().name, "Save");
        assert_eq!(table.matching_press(&press(Key::Enter)).unwrap().action, 2);
        assert_eq!(table.matching_press(&press(Key::Escape)).unwrap().action, 1);
        question.key(Key::Tab, plain());
        assert_eq!(
            question
                .commands()
                .matching_press(&press(Key::Enter))
                .unwrap()
                .action,
            0
        );
        assert_eq!(question.command(0), Outcome::Answered(Unsaved::Discard));
        assert_eq!(question.command(99), Outcome::Nothing);
    }

    #[test]
    fn the_question_names_the_document_and_what_is_about_to_happen() {
        let question = Question::save_changes("holiday.png", "picture", Leaving::OpeningAnother);
        assert_eq!(
            question.title(),
            "Save changes to \u{201c}holiday.png\u{201d}?"
        );
        assert!(question.message().contains("open another picture"));
        let labels: Vec<&str> = question
            .choices()
            .iter()
            .map(|choice| choice.label.as_str())
            .collect();
        assert_eq!(labels, ["Don't save", "Cancel", "Save"]);
    }

    #[test]
    fn enter_saves_and_escape_cancels() {
        let mut question = Question::save_changes("notes", "text", Leaving::Closing);
        assert_eq!(
            question.key(Key::Enter, plain()),
            Outcome::Answered(Unsaved::Save)
        );
        assert_eq!(
            question.key(Key::Escape, plain()),
            Outcome::Answered(Unsaved::Cancel)
        );
    }

    #[test]
    fn tab_and_the_arrows_walk_the_answers_and_enter_gives_the_one_reached() {
        let mut question = Question::save_changes("notes", "text", Leaving::Closing);
        assert_eq!(question.focused(), 2);
        assert_eq!(question.key(Key::Tab, plain()), Outcome::Changed);
        assert_eq!(question.focused(), 0, "Tab goes round");
        let shift = TextFieldModifiers {
            shift: true,
            ..plain()
        };
        question.key(Key::Tab, shift);
        question.key(Key::Left, plain());
        assert_eq!(question.focused(), 1);
        question.key(Key::Left, plain());
        assert_eq!(
            question.key(Key::Enter, plain()),
            Outcome::Answered(Unsaved::Discard)
        );
        assert_eq!(question.key(Key::Character, plain()), Outcome::Nothing);
    }

    #[test]
    fn a_press_begun_and_ended_on_an_answer_gives_it() {
        let mut question = Question::save_changes("notes", "text", Leaving::Closing);
        let placed = question.lay_out(WINDOW, &text()).clone();
        let discard = placed.buttons[0];
        let save = placed.buttons[2];
        question.pointer_moved(Some((discard.centre_x(), discard.centre_y())));
        assert!(question.press());
        assert_eq!(question.state(0), ButtonState::Pressed);
        // Slid off onto another answer: nothing is given.
        question.pointer_moved(Some((save.centre_x(), save.centre_y())));
        assert_eq!(question.release(), Outcome::Changed);
        question.press();
        assert_eq!(question.release(), Outcome::Answered(Unsaved::Save));
    }

    #[test]
    fn a_press_on_the_window_behind_keeps_everything_as_it_was() {
        let mut question = Question::save_changes("notes", "text", Leaving::Closing);
        question.lay_out(WINDOW, &text());
        question.pointer_moved(Some((2, 2)));
        question.press();
        assert_eq!(question.release(), Outcome::Answered(Unsaved::Cancel));
    }

    #[test]
    fn a_recovered_copy_is_offered_and_kept_by_default() {
        let mut question = Question::recover("Paint", "holiday.png", "14:02");
        assert!(question.message().contains("Paint ended without saving"));
        assert!(question.message().contains("14:02"));
        assert_eq!(
            question.key(Key::Escape, plain()),
            Outcome::Answered(Recovered::Later)
        );
        assert_eq!(
            question.key(Key::Enter, plain()),
            Outcome::Answered(Recovered::Recover)
        );
    }

    #[test]
    fn point_at_names_the_question_and_its_answers() {
        let mut question = Question::save_settings("the streaming services", "the page closes");
        assert_eq!(
            question.message(),
            "Changes to the streaming services are lost if the page closes without saving them."
        );
        let placed = question.lay_out(WINDOW, &text()).clone();
        let save = placed.buttons[2];
        let (x, y) = (f64::from(save.centre_x()), f64::from(save.centre_y()));
        let mut hierarchy = Hierarchy::new();
        assert!(question.inspect(&mut hierarchy, x, y));
        let names: Vec<String> = hierarchy
            .finish(x, y)
            .expect("an answer")
            .nodes
            .into_iter()
            .map(|node| node.label)
            .collect();
        assert!(names.contains(&"Save changes?".to_owned()), "{names:?}");
        assert!(names.contains(&"Save".to_owned()), "{names:?}");
    }

    #[test]
    fn leaving_a_page_never_says_the_window_closes() {
        use crate::regional::{with_preferences, Language};
        let in_language = |language, check: &mut dyn FnMut()| {
            let preferences = crate::regional::Preferences {
                language,
                ..Default::default()
            };
            with_preferences(&preferences, check);
        };
        let mut question = Question::save_settings_leaving("the network settings");
        assert_eq!(
            question.message(),
            "Changes to the network settings are lost if you leave this page without saving them."
        );
        in_language(Language::German, &mut || {
            let german = "Ihre Änderungen gehen verloren, wenn Sie diese Seite verlassen, ohne \
                          sie zu speichern.";
            assert_eq!(
                Question::save_settings_leaving("the network settings").message(),
                german
            );
            question.refresh_settings_context("the network settings");
            assert_eq!(question.message(), german);
            assert_eq!(question.title(), "Änderungen speichern?");
        });
        for language in Language::ALL {
            in_language(language, &mut || {
                assert_ne!(
                    Question::save_settings_leaving("the network settings").message(),
                    Question::save_settings_closing("the network settings").message(),
                    "{language:?}"
                );
            });
        }
        question.refresh_settings_context("the sound settings");
        assert_eq!(
            question.message(),
            "Changes to the sound settings are lost if you leave this page without saving them."
        );
    }

    #[test]
    fn the_question_is_drawn_where_it_was_laid_out() {
        let mut question = Question::save_changes("notes", "text", Leaving::Closing);
        let text = text();
        question.lay_out(WINDOW, &text);
        let (width, height) = (WINDOW.width, WINDOW.height);
        let mut bytes = vec![0; (width * height * 4) as usize];
        let mut canvas = crate::canvas::Canvas::new(&mut bytes, width, height, 1);
        question.paint(&mut canvas, &text);
        crate::frame_png::keep(&bytes, width, height, 1);
        let panel = question.placed().expect("laid out").panel;
        let at = ((panel.centre_y() * width + panel.centre_x()) * 4) as usize;
        assert_ne!(&bytes[at..at + 3], &[0, 0, 0], "the panel is drawn");
    }
}
