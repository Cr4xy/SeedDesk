//! Paint's own questions, in the shared document question's clothes: whether
//! to save over a file another program changed, and whether to close while an
//! export failed. While one stands it takes every press and key, as the shared
//! **Save changes?** does.

use std::path::{Path, PathBuf};
use std::time::Instant;

use seeddesk_app_documents::commands::{Table, DOCUMENT_COMMAND_START};
use seeddesk_app_documents::document::question::{Choice, Outcome};
use seeddesk_app_documents::document::Question;
use seeddesk_app_drawing::widget::Hierarchy;
use seeddesk_app_widgets::controls::Look;
use seeddesk_app_widgets::theme;
use seeddesk_ui::moved_controls::MovedControls;
use seeddesk_ui::ButtonState;

use super::App;
use crate::canvas::Canvas;
use crate::exports::Failure;
use crate::geom::Rect;
use crate::messages;
use crate::text::Text;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reply {
    Cancel,
    SaveAs,
    Replace,
    RetryExport,
    CloseAnyway,
}

#[derive(Clone, Debug)]
enum About {
    /// Another program changed the file a Save was about to replace.
    Changed(PathBuf),
    /// The window is to close, and this export was never written. `accepted`
    /// holds the failures the person already chose to close over.
    Export {
        failure: Box<Failure>,
        accepted: Vec<u64>,
        retry: bool,
    },
}

impl About {
    fn words(&self) -> (String, String, Vec<(Reply, &'static str, Look)>) {
        let cancel = (Reply::Cancel, messages::text("Cancel"), Look::Plain);
        match self {
            Self::Changed(path) => (
                messages::text("Another program changed this file").to_owned(),
                named(
                    "{name} is no longer the picture you opened or last saved here. Replacing it loses what the other program saved. Your changes stay in this window until you decide.",
                    "The file is no longer the picture you opened or last saved here. Replacing it loses what the other program saved. Your changes stay in this window until you decide.",
                    path,
                ),
                vec![
                    cancel,
                    (Reply::SaveAs, messages::text("Save as…"), Look::Plain),
                    (Reply::Replace, messages::text("Replace"), Look::Danger),
                ],
            ),
            Self::Export { failure, retry, .. } => {
                let mut message = named(
                    "The export to {name} failed. If you close now, that JPEG file will not be written.",
                    "The JPEG export failed. If you close now, that JPEG file will not be written.",
                    &failure.path,
                );
                message.push('\n');
                message.push_str(&failure.reason.render());
                let mut choices = vec![cancel];
                if *retry {
                    let label = messages::text("Retry export");
                    choices.push((Reply::RetryExport, label, Look::Plain));
                }
                let label = messages::text("Close anyway");
                choices.push((Reply::CloseAnyway, label, Look::Danger));
                (
                    messages::text("Close without the exported copy?").to_owned(),
                    message,
                    choices,
                )
            }
        }
    }
}

/// `key` with the file's name in it, or `heading` and the whole path for a name
/// no message holds.
fn named(key: &'static str, heading: &'static str, path: &Path) -> String {
    messages::notice_or_detail(
        key,
        &[("name", &crate::view::file_name(path))],
        heading,
        path.display().to_string(),
    )
    .render()
}

pub(super) struct Asked {
    about: About,
    question: Question<Reply>,
    /// Holds the answers still for a moment when the question came by itself,
    /// under a pointer that may be about to press something else.
    guard: MovedControls<usize, Rect, bool>,
    /// Whether the button came down while this stood. One let go that was
    /// pressed before belongs to what it was pressed on.
    pressed: bool,
}

impl Asked {
    fn new(about: About, unasked: bool, window: Rect, text: &Text, now: Instant) -> Self {
        let (title, message, choices) = about.words();
        let choices = choices
            .into_iter()
            .map(|(reply, label, look)| Choice::new(reply, label, look))
            .collect();
        let mut asked = Self {
            about,
            question: Question::new(title, message, choices, 0),
            guard: MovedControls::default(),
            pressed: false,
        };
        if unasked {
            asked.guard.observe(false, [], now);
        }
        asked.lay_out(window, text, now);
        asked
    }

    fn lay_out(&mut self, window: Rect, text: &Text, now: Instant) {
        let buttons = self.question.lay_out(window, text).buttons.clone();
        self.guard
            .observe(true, buttons.into_iter().enumerate(), now);
    }

    fn reword(&mut self) {
        let (title, message, choices) = self.about.words();
        let labels: Vec<_> = choices.iter().map(|(_, label, _)| *label).collect();
        self.question.reword(title, message, &labels);
    }

    fn press(&mut self, now: Instant) {
        self.pressed = true;
        self.guard.press(self.question.hovered().as_ref(), now);
        self.question.press();
    }

    /// The button came up: the answer given, if any.
    fn release(&mut self, now: Instant) -> Option<Reply> {
        if !std::mem::take(&mut self.pressed) {
            return None;
        }
        let settled = self
            .question
            .hovered()
            .is_none_or(|answer| self.guard.release(&answer, now));
        match self.question.release() {
            Outcome::Answered(reply) if settled => Some(reply),
            _ => None,
        }
    }
}

impl App {
    /// Whether a question, Paint's own or the document's, or File Explorer
    /// asking which file, stands in front of the window.
    pub fn standing(&self) -> bool {
        self.asked.is_some() || self.document.standing()
    }

    /// Put `about` in front of the window. `unasked` says no press of the
    /// person's brought it, so whatever they are in the middle of ends first.
    fn ask(&mut self, about: About, unasked: bool) {
        if unasked {
            self.let_go();
        }
        self.dialog = None;
        self.asked = Some(Asked::new(
            about,
            unasked,
            self.layout().window,
            &self.text,
            self.now(),
        ));
        self.repaint.whole();
    }

    /// End a stroke, a drag or a press under way where it stands: the button's
    /// coming up is for whatever now stands in front to hear.
    pub(super) fn let_go(&mut self) {
        self.finish_pen();
        if let Some((x, y)) = self.pointer {
            self.finish_drag(x, y);
        }
        self.view.drop_hold();
        self.column_scroll.release();
        self.buttons.cancel();
    }

    pub(super) fn ask_about_changed_file(&mut self, path: PathBuf) {
        self.ask(About::Changed(path), true);
    }

    /// Ask about the first failed export nobody accepted losing yet. Says
    /// whether one had to be asked about.
    pub(super) fn ask_about_failed_export(&mut self, accepted: Vec<u64>, unasked: bool) -> bool {
        let Some(failure) = self
            .jpeg_export
            .failures()
            .find(|failure| !accepted.contains(&failure.id))
            .cloned()
        else {
            return false;
        };
        let retry = self.can_retry_jpeg_export(failure.id);
        let failure = Box::new(failure);
        self.ask(
            About::Export {
                failure,
                accepted,
                retry,
            },
            unasked,
        );
        true
    }

    fn answer_asked(&mut self, reply: Reply) {
        let Some(asked) = self.asked.take() else {
            return;
        };
        self.repaint.whole();
        match (asked.about, reply) {
            (About::Changed(_), Reply::SaveAs) => {
                let step = self.document.save_as();
                self.carry_out(step);
            }
            (About::Changed(path), Reply::Replace) => {
                let step = self.save_over(&path);
                self.carry_out(step);
            }
            (About::Changed(_), _) => {
                // A Close, New or Open waiting for this save does not happen.
                self.document.cancel_pending_leave();
                self.report("");
            }
            (About::Export { failure, .. }, Reply::RetryExport) => {
                // The window closes once the copy is written, and asks again
                // should it fail again.
                self.close_after_export = self.retry_jpeg_export(failure.id);
            }
            (
                About::Export {
                    failure,
                    mut accepted,
                    ..
                },
                Reply::CloseAnyway,
            ) => {
                accepted.push(failure.id);
                self.close_past_exports(accepted, false);
            }
            (About::Export { .. }, _) => {}
        }
    }

    pub(super) fn asked_key(&mut self, press: &super::KeyPress) {
        let (key, _) = press.typing();
        let Some(asked) = &mut self.asked else {
            return;
        };
        match asked.question.key(key, press.modifiers) {
            Outcome::Answered(reply) => self.answer_asked(reply),
            Outcome::Changed => self.repaint.whole(),
            Outcome::Nothing => {}
        }
    }

    pub(super) fn asked_pointer_moved(&mut self, at: Option<(i32, i32)>) {
        if let Some(asked) = &mut self.asked {
            let changed = asked.question.pointer_moved(at);
            self.repaint.whole_if(changed);
        }
    }

    pub(super) fn asked_pressed(&mut self) {
        let now = self.now();
        if let Some(asked) = &mut self.asked {
            asked.press(now);
            self.repaint.whole();
        }
    }

    pub(super) fn asked_released(&mut self) {
        let now = self.now();
        let reply = self.asked.as_mut().and_then(|asked| asked.release(now));
        if let Some(reply) = reply {
            self.answer_asked(reply);
        }
        self.repaint.whole();
    }

    pub(super) fn asked_wait(&self) -> Option<std::time::Duration> {
        self.asked.as_ref()?.guard.wait(self.now())
    }

    pub(super) fn tick_asked(&mut self) {
        let now = self.now();
        if let Some(asked) = &mut self.asked {
            let changed = asked.guard.expire(now);
            self.repaint.whole_if(changed);
        }
    }

    pub(super) fn reword_asked(&mut self) {
        if let Some(asked) = &mut self.asked {
            asked.reword();
        }
    }

    pub fn asked_button_state(&self) -> Option<ButtonState> {
        let asked = self.asked.as_ref()?;
        let answer = asked.question.hovered()?;
        Some(if asked.guard.enabled(&answer, self.now()) {
            asked.question.state(answer)
        } else {
            ButtonState::Disabled
        })
    }

    pub fn paint_asked(&mut self, canvas: &mut Canvas, text: &Text) {
        let window = self.layout().window;
        let now = self.now();
        let Some(asked) = &mut self.asked else {
            return;
        };
        asked.lay_out(window, text, now);
        asked.question.paint(canvas, text);
        for area in asked.guard.inactive_rects(now) {
            canvas.fill_blended(*area, theme::role_dialog(), 0.6);
        }
    }

    pub fn inspect_asked(&self, hierarchy: &mut Hierarchy, x: f64, y: f64) -> bool {
        self.asked
            .as_ref()
            .is_some_and(|asked| asked.question.inspect(hierarchy, x, y))
    }

    pub fn asked_areas(&self) -> Vec<Rect> {
        self.asked
            .as_ref()
            .and_then(|asked| asked.question.placed())
            .map(|placed| placed.areas().collect())
            .unwrap_or_default()
    }

    /// The standing question's answers before every other command, none of which
    /// runs meanwhile.
    pub(super) fn with_asked_commands(&self, mut table: Table<u32>) -> Table<u32> {
        let Some(asked) = &self.asked else {
            return table;
        };
        for entry in &mut table.commands {
            entry.enabled = false;
        }
        let mut answers = asked
            .question
            .commands()
            .map(|index| DOCUMENT_COMMAND_START + index as u32)
            .commands;
        answers.append(&mut table.commands);
        table.commands = answers;
        table
    }

    pub(super) fn asked_command(&mut self, action: u32) -> bool {
        let Some(asked) = &self.asked else {
            return false;
        };
        if let Some(Outcome::Answered(reply)) = action
            .checked_sub(DOCUMENT_COMMAND_START)
            .map(|index| asked.question.command(index as usize))
        {
            self.answer_asked(reply);
        }
        true
    }

    #[cfg(test)]
    pub fn asked_words(&self) -> Option<(String, Vec<String>)> {
        self.asked.as_ref().map(|asked| {
            let labels = asked.question.choices().iter();
            (
                asked.question.title().to_owned(),
                labels.map(|choice| choice.label.clone()).collect(),
            )
        })
    }

    /// Answer the standing question by the words on its button.
    #[cfg(test)]
    #[track_caller]
    pub fn answer_asked_for_test(&mut self, label: &str) {
        let (_, labels) = self.asked_words().expect("a question stands");
        let index = labels.iter().position(|shown| shown == label).unwrap();
        assert!(self.run_window_command(DOCUMENT_COMMAND_START + index as u32));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A question nobody asked for arrives under a pointer about to press
    /// something else: neither that press nor one made at once answers it.
    #[test]
    fn a_question_that_comes_by_itself_takes_only_a_press_made_after_it_settled() {
        let text = Text::new().unwrap();
        let window = Rect::new(0, 0, 800, 600);
        let start = Instant::now();
        let about = || About::Changed("/pictures/shared.png".into());
        let mut asked = Asked::new(about(), true, window, &text, start);
        let replace = asked.question.placed().unwrap().buttons[2];
        let on_replace = Some((replace.x + 3, replace.y + 3));
        asked.question.pointer_moved(on_replace);
        assert_eq!(asked.release(start), None, "its press was not this one's");
        asked.press(start);
        assert_eq!(asked.release(start + Duration::from_secs(5)), None);
        let settled = start + seeddesk_ui::appearance::TARGET_SETTLE;
        asked.press(settled);
        assert_eq!(asked.release(settled), Some(Reply::Replace));

        let mut pressed_for = Asked::new(about(), false, window, &text, start);
        pressed_for.question.pointer_moved(on_replace);
        pressed_for.press(start);
        assert_eq!(pressed_for.release(start), Some(Reply::Replace));
    }
}
