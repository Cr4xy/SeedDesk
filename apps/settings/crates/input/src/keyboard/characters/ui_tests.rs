//! Real KeyboardPage/Input consumer paths over manually delivered provider work.
use std::time::Instant;

use seeddesk_app_ui::clipboard::{Clipboard, TYPES};
use seeddesk_app_widgets::field_input::Input;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym, Modifiers};
use smithay_client_toolkit::seat::pointer::{PointerEventKind, BTN_LEFT};

use crate::keyboard::{
    app::{App, Target},
    character_view, fixture,
    geom::Rect,
    KeyboardPage,
};
use crate::page::Page as _;

use super::data::Error;
use super::model::test_support::{self, Deliveries};
use super::{CopyFailure, CopyState, Scalar, State};

const PREVIOUS: &[u8] = b"previous clipboard snapshot";

struct Window {
    page: KeyboardPage,
    input: Input,
    deliveries: Deliveries,
    // The same arbitrary epoch is supplied to every poll. No assertion or
    // delivery depends on elapsed time, a deadline or a worker schedule.
    now: Instant,
}

impl Window {
    fn new() -> Self {
        let mut app = fixture::app();
        let (model, deliveries) = test_support::fixture(super::tests::dataset());
        app.characters = model;
        let mut page = KeyboardPage::from_test_app(app);
        page.resized(1100, 800);
        let mut input = Input::new(Clipboard::in_process());
        input.clipboard.hold(
            TYPES
                .iter()
                .map(|format| ((*format).into(), PREVIOUS.to_vec()))
                .collect(),
        );
        page.keyboard_focus(&mut input, true);
        Self {
            page,
            input,
            deliveries,
            now: Instant::now(),
        }
    }

    fn app(&mut self) -> &mut App {
        self.page.test_app()
    }

    fn key(&mut self, keysym: Keysym, typed: Option<&str>, modifiers: Modifiers) {
        let event = KeyEvent {
            time: 0,
            raw_code: 0,
            keysym,
            utf8: typed.map(str::to_owned),
        };
        self.page.key(&mut self.input, &event, modifiers);
    }

    fn query(&mut self, query: &str) {
        self.key(
            Keysym::a,
            None,
            Modifiers {
                ctrl: true,
                ..Modifiers::default()
            },
        );
        for character in query.chars() {
            self.key(
                Keysym::from_char(character),
                Some(&character.to_string()),
                Modifiers::default(),
            );
        }
        assert_eq!(self.app().characters.query(), query);
    }

    fn poll(&mut self) {
        self.page.poll(Some(&mut self.input), self.now);
    }

    fn answer_queries(&mut self) {
        // Every request is finite and delivery is explicit. Typing coalesces
        // unsent queries; polling a cancelled reply admits only the newest.
        while !self.deliveries.borrow().is_empty() {
            let delivery = test_support::take(&self.deliveries);
            delivery.send.send(delivery.request.run()).unwrap();
            self.poll();
        }
        assert!(!self.app().characters.busy());
    }

    fn pointer(&mut self, pressed: bool, at: (f64, f64), serial: u32) {
        let kind = if pressed {
            PointerEventKind::Press {
                time: 0,
                button: BTN_LEFT,
                serial,
            }
        } else {
            PointerEventKind::Release {
                time: 0,
                button: BTN_LEFT,
                serial,
            }
        };
        self.page
            .pointer(&mut self.input, &kind, at, Modifiers::default());
    }

    fn click(&mut self, at: (f64, f64), serial: u32) {
        self.pointer(true, at, serial);
        self.pointer(false, at, serial);
    }

    fn row(&mut self, scalar: Scalar) -> (f64, f64) {
        let row = character_view::compute(self.app())
            .rows
            .into_iter()
            .find(|row| row.scalar == scalar)
            .expect("visible fixture row");
        point(row.area)
    }

    fn copy_button(&mut self) -> (f64, f64) {
        point(character_view::compute(self.app()).review.copy)
    }

    fn clipboard_is(&self, bytes: &[u8]) {
        for format in TYPES {
            assert_eq!(
                &*self.input.clipboard.held(format).expect("clipboard format"),
                bytes
            );
        }
    }
}

fn point(area: Rect) -> (f64, f64) {
    assert!(area.width > 16 && area.height > 0);
    // Stay inside the row without landing on the old columns' divider.
    (
        f64::from(area.x + 8),
        f64::from(area.y) + f64::from(area.height) / 2.0,
    )
}

fn scalar(value: u32) -> Scalar {
    Scalar::from_u32(value).unwrap()
}

#[test]
fn a_held_copy_press_cannot_retarget_after_selection_or_query_changes() {
    for change_query in [false, true] {
        let mut window = Window::new();
        window.query("plus");
        window.answer_queries();
        let minus = window.row(scalar(0xB1));
        window.click(minus, 7);
        assert_eq!(window.app().characters.selected(), Some(scalar(0xB1)));
        let copy = window.copy_button();
        window.pointer(true, copy, 8);
        assert_eq!(
            window.app().pressed,
            Some(Target::CharacterCopy(scalar(0xB1)))
        );

        let replacement = if change_query {
            window.query("latin");
            window.answer_queries();
            window.key(Keysym::Down, None, Modifiers::default());
            scalar(0x41)
        } else {
            window.key(Keysym::Up, None, Modifiers::default());
            scalar(0x2B)
        };
        assert_eq!(window.app().characters.selected(), Some(replacement));
        assert_eq!(
            window.app().pressed,
            Some(Target::CharacterCopy(scalar(0xB1)))
        );
        window.pointer(false, copy, 9);
        window.clipboard_is(PREVIOUS);
        assert_eq!(window.app().characters.copy_state(), &CopyState::Idle);
        assert!(window.app().character_view.copy.is_none());

        // Only a new press starting on the new scalar can publish it.
        window.click(copy, 10);
        window.clipboard_is(replacement.value().to_string().as_bytes());
    }
}

#[test]
fn the_page_adapter_copies_exact_utf8_and_native_refusal_preserves_the_previous_snapshot() {
    let mut window = Window::new();
    window.query("plus minus");
    window.answer_queries();
    window.clipboard_is(PREVIOUS);
    let minus = window.row(scalar(0xB1));
    window.click(minus, 0);
    assert_eq!(
        window.app().characters.review().unwrap().scalar,
        scalar(0xB1)
    );
    window.clipboard_is(PREVIOUS);

    let copy = window.copy_button();
    window.click(copy, 0);
    assert_eq!(
        window.app().characters.copy_state(),
        &CopyState::Refused(CopyFailure::Unavailable)
    );
    window.clipboard_is(PREVIOUS);

    // A fresh native input serial comes through the actual pointer adapter;
    // Enter then follows the page's declared command into native Copy.
    window.click(minus, 23);
    window.key(Keysym::Return, None, Modifiers::default());
    assert_eq!(
        window.app().characters.copy_state(),
        &CopyState::Copied(scalar(0xB1))
    );
    window.clipboard_is(&[0xC2, 0xB1]);
    let snapshot = window.input.clipboard.held(TYPES[0]).unwrap();
    window.query("latin");
    window.answer_queries();
    let letter = window.row(scalar(0x41));
    window.click(letter, 24);
    window.page.closing();
    assert_eq!(window.app().characters.state(), &State::Closed);
    window.clipboard_is(&[0xC2, 0xB1]);
    assert_eq!(&*snapshot, &[0xC2, 0xB1]);
}

#[test]
fn hiding_or_closing_the_page_during_pending_work_releases_data_and_rejects_late_delivery() {
    for closing in [false, true] {
        let mut window = Window::new();
        window.query("plus minus");
        window.answer_queries();
        let session = test_support::session(&window.app().characters);
        let weak = session.weak_data();
        window.query("latin");
        // Retire the first keystroke's obsolete request so this is the
        // latest query's successful but not yet observed answer.
        let obsolete = test_support::take(&window.deliveries);
        let cancelled = obsolete.request.run();
        assert!(matches!(&cancelled, Err(Error::Cancelled)));
        obsolete.send.send(cancelled).unwrap();
        window.poll();
        let delivery = test_support::take(&window.deliveries);
        assert_eq!(delivery.request.typed, "latin");
        let answer = delivery.request.run();
        assert!(answer.is_ok());
        assert!(window.app().characters.busy());
        assert!(weak.upgrade().is_some());

        if closing {
            window.page.closing();
        } else {
            window.page.shown(false);
        }
        assert_eq!(window.app().characters.state(), &State::Closed);
        assert!(!session.loaded());
        assert!(weak.upgrade().is_none());
        assert!(window.app().character_view.search.is_empty());
        assert!(window.app().character_view.copy.is_none());
        assert!(matches!(delivery.request.run(), Err(Error::Cancelled)));
        // Even success produced just before closure cannot restore the view.
        delivery.send.send(answer).unwrap();
        window.poll();
        assert_eq!(window.app().characters.state(), &State::Closed);
        assert!(window.app().characters.rows().is_empty());
        assert!(weak.upgrade().is_none());
        assert!(window.deliveries.borrow().is_empty());
        window.clipboard_is(PREVIOUS);
    }
}
