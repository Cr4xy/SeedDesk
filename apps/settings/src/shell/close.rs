//! The window's one close attempt, shared by every already-open page.
use super::*;
use crate::localization::{message, text as t};
use crate::page::Preclose;
use seeddesk_app_documents::document::{question::Outcome, Unsaved};
use seeddesk_control_ui::leaving::{Leaving, UnsavedForm};

/// What consuming the final close receipt requires from the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseOutcome {
    Idle,
    Ready,
    Changed,
}

impl Shell {
    pub(super) fn refresh_close_language(&mut self) {
        let (what, _, _) = self.close_state();
        self.leaving
            .refresh_language_with_unsaved(Self::unsaved_form(what.as_deref()));
        self.layout_question();
    }

    fn close_state(&self) -> (Option<String>, bool, bool) {
        let mut names = Vec::new();
        let mut unsaved = false;
        let mut saving = false;
        for page in self.pages.iter().flatten() {
            match page.preclose() {
                Preclose::Clean => {}
                Preclose::Unsaved(name) => {
                    if !names.contains(&name) {
                        names.push(name);
                    }
                    unsaved = true;
                }
                Preclose::Saving(name) => {
                    if !names.contains(&name) {
                        names.push(name);
                    }
                    saving = true;
                }
            }
        }
        let what = if names.is_empty() {
            None
        } else {
            Some(
                names
                    .into_iter()
                    .map(str::to_owned)
                    .reduce(|first, second| {
                        message("settings-list", &[("first", &first), ("second", &second)])
                    })
                    .unwrap(),
            )
        };
        (what, unsaved, saving)
    }

    fn unsaved_form(what: Option<&str>) -> Option<UnsavedForm> {
        what.map(|what| UnsavedForm {
            what: what.to_owned(),
            save: String::new(),
        })
    }

    pub fn request_close(&mut self, input: &mut Input) -> bool {
        if self.leaving.asking() || self.leaving.waiting() {
            return false;
        }
        for (_, page) in self.opened() {
            page.prepare_close();
        }
        let (what, unsaved, saving) = self.close_state();
        if what.is_none() {
            return true;
        }
        self.review_after_wait = false;
        self.present_close(input, what.as_deref(), unsaved, saving);
        false
    }

    fn present_close(
        &mut self,
        input: &mut Input,
        what: Option<&str>,
        unsaved: bool,
        saving: bool,
    ) {
        // The close question owns the keyboard, including when another page
        // supplied its unsaved draft. Revoke transient page prompts first.
        if self.keyboard && self.focus == Focus::Page {
            if let Some(page) = self.current() {
                page.keyboard_focus(input, false);
            }
        }
        self.leave_page(input);
        self.capture = None;
        self.pressed = None;
        self.hovered = None;
        self.cancel_search_press();
        self.sidebar_split.give_keys_back();
        self.leaving = Leaving::new(Self::unsaved_form(what));
        self.close_pressed = false;
        if saving && !unsaved {
            self.wait_for_close(what);
        } else {
            self.leaving.ask();
        }
        self.layout_question();
    }

    fn wait_for_close(&mut self, what: Option<&str>) {
        let key = if what == Some(t("the appearance settings")) {
            "Applying your appearance changes…"
        } else {
            "Saving your changes…"
        };
        let message = self
            .pages
            .iter()
            .flatten()
            .filter(|page| matches!(page.preclose(), Preclose::Saving(_)))
            .find_map(|page| page.leave_wait_message())
            .unwrap_or_else(|| crate::localization::owned(key, &[]));
        self.leaving
            .wait_for_message(1, message)
            .expect("validated Settings waiting message");
        self.close_pressed = false;
        self.layout_question();
    }

    pub fn poll_close(&mut self, input: &mut Input) -> bool {
        if !self.leaving.waiting() {
            return false;
        }
        let (what, unsaved, saving) = self.close_state();
        if saving && !unsaved {
            return false;
        }
        if self.review_after_wait && unsaved {
            self.review_after_wait = false;
            self.present_close(input, what.as_deref(), unsaved, saving);
            if self.pending_navigation.is_some() {
                self.navigation_question();
            }
            return true;
        }
        self.review_after_wait = false;
        self.leaving.heard(1, Self::unsaved_form(what.as_deref()));
        self.close_pressed = false;
        if unsaved {
            for (_, page) in self.opened() {
                page.cancel_close();
            }
            self.cancel_navigation();
            let unsaved_page = |id: &PageId| {
                self.pages[id.index()]
                    .as_ref()
                    .is_some_and(|page| matches!(page.preclose(), Preclose::Unsaved(_)))
            };
            if let Some(id) = Some(self.selected)
                .filter(unsaved_page)
                .or_else(|| PageId::ALL.into_iter().find(unsaved_page))
            {
                let mut already_open =
                    |_| -> Box<dyn Page> { unreachable!("an unsaved page is already open") };
                self.select(id, input, &mut already_open);
                if let Some(page) = self.current() {
                    page.reveal_unsaved(input);
                }
                self.focus_on(Focus::Page, input);
                self.keyboard_entered(input, self.keyboard);
            }
        }
        true
    }

    pub fn take_close(&mut self, input: &mut Input) -> CloseOutcome {
        if !self.leaving.take_close() {
            return CloseOutcome::Idle;
        }
        // A completion can start another retained step before the final close
        // is consumed. Restore the visible, withdrawable attempt, and ask the
        // window to paint it even when the completion was on a hidden page.
        let (what, unsaved, saving) = self.close_state();
        if what.is_some() {
            self.review_after_wait = saving && !unsaved;
            self.present_close(input, what.as_deref(), unsaved, saving);
            if self.pending_navigation.is_some() {
                self.navigation_question();
            }
            return CloseOutcome::Changed;
        }
        if let Some(id) = self.pending_navigation.take() {
            // Only the page changes; withdraw the window-close preparation
            // after the same terminal accounting that allowed navigation.
            for (_, page) in self.opened() {
                page.cancel_close();
            }
            self.ready_navigation = Some(id);
            return CloseOutcome::Changed;
        }
        CloseOutcome::Ready
    }
    pub fn take_navigation(&mut self) -> Option<PageId> {
        self.ready_navigation.take()
    }
    pub fn complete_navigation(&mut self, id: PageId, input: &mut Input, open: Opener<'_>) {
        if id == self.selected {
            if let Some(page) = self.current() {
                page.resume_leave(input);
            }
        } else {
            self.select(id, input, open);
        }
    }
    pub(super) fn navigation_question(&mut self) {
        if !self.leaving.waiting() {
            let what = self.leaving.unsaved().map(|u| u.what.clone());
            if let (Some(q), Some(what)) = (self.leaving.question_mut(), what) {
                *q = seeddesk_app_documents::document::Question::save_settings(
                    &what,
                    "you leave this page",
                );
            }
        }
        self.layout_question();
    }
    fn cancel_navigation(&mut self) {
        self.pending_navigation = None;
        if let Some(page) = self.current() {
            page.cancel_leave();
        }
    }

    pub(super) fn answer_close(&mut self, input: &mut Input, outcome: Outcome<Unsaved>) -> bool {
        let Outcome::Answered(answer) = outcome else {
            return outcome == Outcome::Changed;
        };
        self.review_after_wait = false;
        self.close_pressed = false;
        self.leaving.answered();
        match answer {
            Unsaved::Cancel => {
                for (_, page) in self.opened() {
                    page.cancel_close();
                }
                self.leaving.cancel();
                self.cancel_navigation();
                self.keyboard_entered(input, self.keyboard);
            }
            Unsaved::Discard => {
                for (_, page) in self.opened() {
                    if matches!(page.preclose(), Preclose::Unsaved(_)) {
                        page.discard_before_close();
                    }
                }
                let (what, unsaved, saving) = self.close_state();
                if saving {
                    self.wait_for_close(what.as_deref());
                } else if unsaved {
                    self.leaving = Leaving::new(Self::unsaved_form(what.as_deref()));
                    self.leaving.ask();
                    self.layout_question();
                } else {
                    self.leaving.may_close();
                }
            }
            Unsaved::Save => {
                for (_, page) in self.opened() {
                    if matches!(page.preclose(), Preclose::Unsaved(_)) {
                        page.save_before_close();
                    }
                }
                let (what, _, _) = self.close_state();
                self.wait_for_close(what.as_deref());
                self.poll_close(input);
            }
        }
        if self.pending_navigation.is_some() {
            self.navigation_question();
        }
        true
    }

    pub(super) fn close_command(&mut self, input: &mut Input, action: u32) -> bool {
        let outcome = self
            .leaving
            .question_mut()
            .map(|q| q.command(action as usize));
        outcome.is_some_and(|outcome| self.answer_close(input, outcome))
    }

    pub(super) fn close_key(
        &mut self,
        input: &mut Input,
        event: &KeyEvent,
        modifiers: Modifiers,
    ) -> bool {
        let named = keys::KeyPress::read(
            event.keysym.raw(),
            event.utf8.as_deref(),
            keys::modifiers(modifiers),
        )
        .named;
        if let Some(key) = named {
            let outcome = self
                .leaving
                .question_mut()
                .unwrap()
                .key(key, keys::modifiers(modifiers));
            self.answer_close(input, outcome);
        }
        true
    }

    pub(super) fn close_pointer(
        &mut self,
        input: &mut Input,
        kind: &PointerEventKind,
        position: (f64, f64),
    ) -> bool {
        let at = if matches!(kind, PointerEventKind::Leave { .. }) {
            None
        } else {
            Some((position.0 as i32, position.1 as i32))
        };
        let q = self.leaving.question_mut().unwrap();
        q.pointer_moved(at);
        let outcome = match kind {
            PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                self.close_pressed = true;
                q.press();
                Outcome::Changed
            }
            PointerEventKind::Release { button, .. }
                if *button == BTN_LEFT && self.close_pressed =>
            {
                self.close_pressed = false;
                q.release()
            }
            PointerEventKind::Leave { .. } => {
                self.close_pressed = false;
                Outcome::Changed
            }
            _ => Outcome::Changed,
        };
        self.answer_close(input, outcome);
        true
    }

    pub fn layout_question(&mut self) {
        if let Some(q) = self.leaving.question_mut() {
            let _appearance = seeddesk_ui::appearance::TrustedSurface::enter();
            q.lay_out(Rect::new(0, 0, self.width, self.height), &self.text);
        }
    }

    pub fn paint_question(&self, canvas: &mut seeddesk_app_drawing::canvas::Canvas) {
        if let Some(q) = self.leaving.question() {
            q.paint(canvas, &self.text);
        }
    }
}
