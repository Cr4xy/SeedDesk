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

/// Leaving the Network page while the Appearance page, opened earlier, holds `other`.
fn two_pages(other: State) -> (Shell, Input, Rc<Cell<State>>, Rc<Cell<State>>) {
    let (mut shell, input, leaving, _) = fixture(State::Dirty);
    let kept = Rc::new(Cell::new(other));
    shell.install_page(
        PageId::Appearance,
        Box::new(Retained {
            state: kept.clone(),
            leave: false,
            resumed: Rc::new(Cell::new(false)),
            network: false,
        }),
    );
    (shell, input, leaving, kept)
}

fn in_german(check: impl FnOnce()) {
    seeddesk_settings_ui::test_support::with_language(seeddesk_locale::Language::German, check);
}

#[test]
fn leaving_a_page_discards_and_saves_that_page_alone() {
    for (given, left) in [
        (Unsaved::Discard, State::Clean),
        (Unsaved::Save, State::Saving),
        (Unsaved::Cancel, State::Dirty),
    ] {
        let (mut s, mut input, leaving, kept) = two_pages(State::Dirty);
        s.select(PageId::Mouse, &mut input, &mut opener);
        assert_eq!(
            s.leaving.question().unwrap().message(),
            "Changes to the network settings are lost if you leave this page without saving them.",
            "the question names only what is being left"
        );
        answer(&mut s, &mut input, given);
        assert_eq!(leaving.get(), left, "{given:?}");
        assert_eq!(kept.get(), State::Dirty, "{given:?} reached another page");
        if given == Unsaved::Cancel {
            continue;
        }
        leaving.set(State::Clean);
        s.poll_close(&mut input);
        assert_eq!(s.take_close(&mut input), CloseOutcome::Changed);
        assert_eq!(s.take_navigation(), Some(PageId::Mouse), "{given:?}");
        assert_eq!(kept.get(), State::Dirty);
    }
}

#[test]
fn another_pages_save_never_holds_up_leaving_a_page() {
    let (mut s, mut input, _, kept) = two_pages(State::Saving);
    s.select(PageId::Mouse, &mut input, &mut opener);
    assert!(s.leaving.asking() && !s.leaving.waiting());
    answer(&mut s, &mut input, Unsaved::Discard);
    assert_eq!(s.take_close(&mut input), CloseOutcome::Changed);
    assert_eq!(s.take_navigation(), Some(PageId::Mouse));
    assert_eq!(kept.get(), State::Saving);
}

#[test]
fn closing_the_window_still_settles_every_opened_page() {
    let (mut s, mut input, network, appearance) = two_pages(State::Dirty);
    assert!(!s.request_window_close(&mut input));
    assert!(s
        .leaving
        .question()
        .unwrap()
        .message()
        .contains("the window closes"));
    answer(&mut s, &mut input, Unsaved::Discard);
    assert_eq!(
        (network.get(), appearance.get()),
        (State::Clean, State::Clean)
    );
    assert_eq!(s.take_close(&mut input), CloseOutcome::Ready);
}

#[test]
fn a_window_close_after_an_answered_leave_asks_about_the_other_pages() {
    let (mut s, mut input, _, kept) = two_pages(State::Dirty);
    s.select(PageId::Mouse, &mut input, &mut opener);
    answer(&mut s, &mut input, Unsaved::Discard);
    // The close arrives before the window's next turn carries the leave out.
    assert!(!s.request_window_close(&mut input));
    assert!(s.leaving.asking());
    assert!(s.pending_navigation.is_none());
    assert_eq!(
        s.leaving.question().unwrap().message(),
        "Changes to the appearance settings are lost if the window closes without saving them."
    );
    assert_eq!(s.take_close(&mut input), CloseOutcome::Idle);
    assert_eq!(kept.get(), State::Dirty);
}

#[test]
fn the_leave_question_keeps_its_wording_in_every_language() {
    const ENGLISH: &str =
        "Changes to the network settings are lost if you leave this page without saving them.";
    const GERMAN: &str =
        "Ihre Änderungen gehen verloren, wenn Sie diese Seite verlassen, ohne sie \
                          zu speichern.";
    let shown = |s: &Shell| s.leaving.question().unwrap().message().to_owned();

    let (mut s, mut input, _, _) = two_pages(State::Dirty);
    in_german(|| {
        s.select(PageId::Mouse, &mut input, &mut opener);
        assert_eq!(shown(&s), GERMAN);
        s.refresh_close_language();
        assert_eq!(shown(&s), GERMAN);
    });
    s.refresh_close_language();
    assert_eq!(shown(&s), ENGLISH);
    in_german(|| {
        s.refresh_close_language();
        assert_eq!(shown(&s), GERMAN, "a language changed while it is asked");
    });

    let (mut s, mut input, _, _) = two_pages(State::Dirty);
    in_german(|| {
        s.request_window_close(&mut input);
        assert!(shown(&s).contains("das Fenster geschlossen wird"));
        s.refresh_close_language();
        assert!(shown(&s).contains("das Fenster geschlossen wird"));
    });
}

#[test]
fn going_back_from_unsaved_changes_asks_first_and_steps_only_once_answered() {
    use super::history::Way;
    let (mut s, mut input, state, _) = fixture(State::Clean);
    s.select(PageId::Mouse, &mut input, &mut opener);
    s.select(PageId::Network, &mut input, &mut opener);
    state.set(State::Dirty);
    for (choice, reached) in [
        (Unsaved::Cancel, PageId::Network),
        (Unsaved::Discard, PageId::Mouse),
    ] {
        assert!(s.travel(Way::Back, &mut input, &mut opener));
        assert_eq!(s.selected, PageId::Network, "the question comes first");
        assert!(s.leaving.asking());
        answer(&mut s, &mut input, choice);
        s.take_close(&mut input);
        if let Some(id) = s.take_navigation() {
            s.complete_navigation(id, &mut input, &mut opener);
        }
        assert_eq!(s.selected, reached);
        assert_eq!(
            s.history.reaches(Way::Forward),
            reached == PageId::Mouse,
            "only a step taken can be taken back"
        );
    }
    assert!(s.travel(Way::Forward, &mut input, &mut opener));
    assert_eq!(s.selected, PageId::Network);
}

#[test]
fn a_search_result_is_shown_on_its_page_once_the_one_before_may_be_left() {
    thread_local! {
        static REVEALED: std::cell::RefCell<Vec<(PageId, String)>> = const {
            std::cell::RefCell::new(Vec::new())
        };
    }
    struct Revealing(PageId, State);
    impl Page for Revealing {
        fn can_leave(&self) -> bool {
            self.1 == State::Clean
        }
        fn preclose(&self) -> Preclose<'_> {
            match self.1 {
                State::Clean => Preclose::Clean,
                _ => Preclose::Unsaved("the network settings"),
            }
        }
        fn discard_before_close(&mut self) {
            self.1 = State::Clean;
        }
        fn reveal(&mut self, setting: &str) -> bool {
            REVEALED.with_borrow_mut(|revealed| revealed.push((self.0, setting.to_owned())));
            true
        }
        crate::test_support::stub_page_methods! {}
    }
    let mut open = |id| -> Box<dyn Page> { Box::new(Revealing(id, State::Clean)) };
    for (choice, revealed) in [
        (Unsaved::Cancel, vec![]),
        (Unsaved::Discard, vec![(PageId::Sound, "Cards".to_owned())]),
    ] {
        let mut s = Shell::new(Text::new().unwrap());
        let mut input = Input::new(Clipboard::default());
        s.selected = PageId::Network;
        s.install_page(
            PageId::Network,
            Box::new(Revealing(PageId::Network, State::Dirty)),
        );
        s.open_hit(Hit::Setting(PageId::Sound, "Cards"), &mut input, &mut open);
        assert_eq!(
            REVEALED.take(),
            [],
            "the page still shown has no such setting"
        );
        answer(&mut s, &mut input, choice);
        s.take_close(&mut input);
        if let Some(id) = s.take_navigation() {
            s.complete_navigation(id, &mut input, &mut open);
        }
        assert_eq!(REVEALED.take(), revealed);
        assert!(s.pending_reveal.is_none());
    }
}
