//! Exercise the existing close question as a deferred navigation decision.
use super::*;
use crate::page::Preclose;
use seeddesk_app_documents::document::{question::Outcome, Unsaved};
use seeddesk_app_widgets::field_input::Clipboard;
use std::{cell::Cell, rc::Rc};
static WAIT_CATALOG: seeddesk_app_services::regional::Catalog =
    seeddesk_app_services::regional::Catalog::new(
        "settings.navigation-test",
        r#"{"network-pending":"Network operation is pending"}"#,
        r#"{"network-pending":"Ein Netzwerkvorgang läuft"}"#,
    );
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Clean,
    Dirty,
    Saving,
}
struct Retained {
    state: Rc<Cell<State>>,
    leave: bool,
    resumed: Rc<Cell<bool>>,
    network: bool,
}
impl Page for Retained {
    fn leave_wait_message(&self) -> Option<seeddesk_app_services::regional::OwnedMessage> {
        self.network.then(|| {
            seeddesk_app_services::regional::OwnedMessage::new(
                &WAIT_CATALOG,
                "network-pending",
                &[],
                None,
            )
        })
    }
    fn can_leave(&self) -> bool {
        self.state.get() == State::Clean
    }
    fn preclose(&self) -> Preclose<'_> {
        match self.state.get() {
            State::Clean => Preclose::Clean,
            State::Dirty => Preclose::Unsaved(if self.network {
                "the network settings"
            } else {
                "the appearance settings"
            }),
            State::Saving => Preclose::Saving(if self.network {
                "the network settings"
            } else {
                "the appearance settings"
            }),
        }
    }
    fn save_before_close(&mut self) {
        if self.state.get() == State::Dirty {
            self.state.set(State::Saving)
        }
    }
    fn discard_before_close(&mut self) {
        if self.state.get() != State::Saving {
            self.state.set(State::Clean)
        }
    }
    fn take_leave_request(&mut self) -> bool {
        std::mem::take(&mut self.leave)
    }
    fn resume_leave(&mut self, _: &mut Input) -> bool {
        self.resumed.set(true);
        true
    }
    fn cancel_leave(&mut self) {
        self.leave = false
    }
    crate::test_support::stub_page_methods! {}
}
fn fixture(state: State) -> (Shell, Input, Rc<Cell<State>>, Rc<Cell<bool>>) {
    let state = Rc::new(Cell::new(state));
    let resumed = Rc::new(Cell::new(false));
    let mut shell = Shell::new(Text::new().unwrap());
    shell.selected = PageId::Network;
    shell.install_page(
        PageId::Network,
        Box::new(Retained {
            state: state.clone(),
            leave: false,
            resumed: resumed.clone(),
            network: true,
        }),
    );
    (shell, Input::new(Clipboard::default()), state, resumed)
}
fn opener(_: PageId) -> Box<dyn Page> {
    Box::new(Retained {
        state: Rc::new(Cell::new(State::Clean)),
        leave: false,
        resumed: Rc::new(Cell::new(false)),
        network: false,
    })
}
fn answer(shell: &mut Shell, input: &mut Input, value: Unsaved) {
    shell.answer_close(input, Outcome::Answered(value));
}
#[test]
fn dirty_navigation_discard_resumes_destination_without_closing_window() {
    let (mut s, mut input, _, _) = fixture(State::Dirty);
    assert!(s.select(PageId::Mouse, &mut input, &mut opener));
    assert_eq!(s.selected, PageId::Network);
    assert!(s.leaving.asking());
    answer(&mut s, &mut input, Unsaved::Discard);
    assert_eq!(s.take_close(&mut input), CloseOutcome::Changed);
    let id = s.take_navigation().unwrap();
    assert_eq!(id, PageId::Mouse);
    s.complete_navigation(id, &mut input, &mut opener);
    assert_eq!(s.selected, PageId::Mouse);
}
#[test]
fn cancel_navigation_keeps_draft_and_clears_destination() {
    let (mut s, mut input, state, _) = fixture(State::Dirty);
    s.select(PageId::Mouse, &mut input, &mut opener);
    answer(&mut s, &mut input, Unsaved::Cancel);
    assert_eq!(state.get(), State::Dirty);
    assert_eq!(s.selected, PageId::Network);
    assert!(s.pending_navigation.is_none());
    assert_eq!(s.take_close(&mut input), CloseOutcome::Idle);
}
#[test]
fn pending_save_blocks_navigation_until_terminal_receipt_and_cancel_never_cancels_save() {
    let (mut s, mut input, state, _) = fixture(State::Saving);
    s.select(PageId::Mouse, &mut input, &mut opener);
    assert!(s.leaving.waiting());
    assert_eq!(s.leaving.question().unwrap().choices().len(), 1);
    seeddesk_app_services::regional::with_preferences(
        &seeddesk_locale::Preferences {
            language: seeddesk_locale::Language::German,
            ..Default::default()
        },
        || {
            s.refresh_close_language();
            assert!(s
                .leaving
                .question()
                .unwrap()
                .message()
                .contains("Netzwerkvorgang"));
            assert!(s.leaving.waiting());
            assert_eq!(state.get(), State::Saving);
        },
    );
    answer(&mut s, &mut input, Unsaved::Cancel);
    assert_eq!(state.get(), State::Saving);
    state.set(State::Clean);
    s.poll_close(&mut input);
    assert_eq!(s.take_close(&mut input), CloseOutcome::Idle);
    assert!(s.take_navigation().is_none());
    assert_eq!(s.selected, PageId::Network);
}
#[test]
fn save_then_success_resumes_navigation_and_failure_retains_page() {
    for success in [false, true] {
        let (mut s, mut input, state, _) = fixture(State::Dirty);
        s.select(PageId::Mouse, &mut input, &mut opener);
        answer(&mut s, &mut input, Unsaved::Save);
        assert_eq!(state.get(), State::Saving);
        state.set(if success { State::Clean } else { State::Dirty });
        s.poll_close(&mut input);
        assert_eq!(
            s.take_close(&mut input),
            if success {
                CloseOutcome::Changed
            } else {
                CloseOutcome::Idle
            }
        );
        if success {
            assert_eq!(s.take_navigation(), Some(PageId::Mouse));
        } else {
            assert!(s.take_navigation().is_none());
            assert!(s.pending_navigation.is_none());
            assert_eq!(s.selected, PageId::Network);
        }
    }
}
#[test]
fn internal_tab_request_uses_same_question_and_resumes_only_after_discard() {
    let (mut s, mut input, _, resumed) = fixture(State::Dirty);
    s.page_mut::<Retained>(PageId::Network).unwrap().leave = true;
    s.poll(&mut input, Instant::now());
    assert!(s.leaving.asking());
    answer(&mut s, &mut input, Unsaved::Discard);
    assert_eq!(s.take_close(&mut input), CloseOutcome::Changed);
    let id = s.take_navigation().unwrap();
    s.complete_navigation(id, &mut input, &mut opener);
    assert!(resumed.get());
    assert_eq!(s.selected, PageId::Network);
}

#[test]
fn clean_opened_network_does_not_override_another_pages_save_wait_message() {
    let (mut s, mut input, _, _) = fixture(State::Clean);
    s.install_page(
        PageId::Appearance,
        Box::new(Retained {
            state: Rc::new(Cell::new(State::Saving)),
            leave: false,
            resumed: Rc::new(Cell::new(false)),
            network: false,
        }),
    );
    s.request_close(&mut input);
    assert_eq!(
        s.leaving.question().unwrap().message(),
        "Applying your appearance changes…"
    );
}
