//! Anti-clickjacking settle guard: consent panels and file dialogs hold input inactive for
//! BAR_SETTLE on show/uncover/refocus (resetting on swallowed typing runs), except a file dialog
//! opened <=3s after the last physical click or non-AltGr Ctrl/Alt/Super/F1-F24 shortcut in the
//! asking launch.
//! To catch presses sent before answers became visible, the broker numbers physical
//! pointer/key/touch/pen presses (mouse-keys reuse the keypad key's number) and reports the count
//! adopted with the previous answer; presses <= the adoption of the first-enabled answer are
//! swallowed (unnumbered remote/OSK input relies on visible settle only, and state resets on
//! generation replacement).

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum SettlingPanel {
    /// The camera, desktop tool, Background and launcher questions.
    ConsentRoute,
    /// A promoted portal question: the share picker, print, file chooser or
    /// wallpaper card.
    PortalQuestion,
    /// The wallpaper card's own buttons.
    WallpaperCard,
}

/// Which question a panel shows, in the panel's own terms: two numbers that
/// differ whenever the question does.
pub(super) type SettlingQuestion = (u64, u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Enabled {
    /// Still settling, or settled while no answer has yet composed it enabled.
    Not,
    /// Request ID whose answer first enabled buttons, awaiting adoption press seq.
    In(u64),
    /// Broker press seq when enabled answers were first adopted on screen.
    Shown(u64),
}

#[derive(Clone, Copy, Debug)]
struct Settle {
    question: SettlingQuestion,
    since: Instant,
    enabled: Enabled,
}

#[derive(Clone, Copy, Debug, Default)]
struct Exchange {
    /// The request being answered, counted from this process's first.
    request: u64,
    press: Option<u64>,
}

thread_local! {
    static EXCHANGE: Cell<Exchange> = Cell::new(Exchange::default());
    static SETTLES: RefCell<BTreeMap<SettlingPanel, Settle>> = const { RefCell::new(BTreeMap::new()) };
}

/// Begins a request; `previous_adopted_at` is the broker's press count when it adopted the previous
/// answer (`None` if that answer was not adopted), and `press` is this request's numbered press.
pub(super) fn request_began(previous_adopted_at: Option<u64>, press: Option<u64>) {
    let previous = EXCHANGE.with(|exchange| {
        let previous = exchange.get().request;
        exchange.set(Exchange {
            request: previous.wrapping_add(1),
            press,
        });
        previous
    });
    SETTLES.with(|settles| {
        for settle in settles.borrow_mut().values_mut() {
            if settle.enabled == Enabled::In(previous) {
                // An answer the broker did not adopt was never shown: the
                // next one to compose the answers enabled is the first.
                settle.enabled = previous_adopted_at.map_or(Enabled::Not, Enabled::Shown);
            }
        }
    });
}

pub(super) fn answered_press() -> Option<u64> {
    EXCHANGE.with(|exchange| exchange.get().press)
}

/// How much longer `question` on `panel` stands visibly inactive, or `None`
/// once its answers are enabled. `None` for `question` says the panel shows
/// nothing, so whatever it shows next arrives anew.
pub(super) fn settle_wait(
    panel: SettlingPanel,
    question: Option<SettlingQuestion>,
) -> Option<Duration> {
    SETTLES.with(|settles| {
        let mut settles = settles.borrow_mut();
        let Some(question) = question else {
            settles.remove(&panel);
            return None;
        };
        let now = keyboard_now();
        let settle = settles
            .entry(panel)
            .and_modify(|settle| {
                if settle.question != question {
                    *settle = Settle {
                        question,
                        since: now,
                        enabled: Enabled::Not,
                    };
                }
            })
            .or_insert(Settle {
                question,
                since: now,
                enabled: Enabled::Not,
            });
        let wait = (settle.since + BAR_SETTLE)
            .checked_duration_since(now)
            .filter(|wait| !wait.is_zero());
        if wait.is_none() && settle.enabled == Enabled::Not {
            settle.enabled = Enabled::In(EXCHANGE.with(|exchange| exchange.get().request));
        }
        wait
    })
}

pub(super) fn press_swallowed(panel: SettlingPanel, question: Option<SettlingQuestion>) -> bool {
    if settle_wait(panel, question).is_some() {
        return true;
    }
    let Some(press) = answered_press() else {
        return false;
    };
    SETTLES.with(|settles| match settles.borrow().get(&panel) {
        Some(Settle {
            enabled: Enabled::Shown(adopted_at),
            ..
        }) => press <= *adopted_at,
        Some(_) => true,
        None => false,
    })
}

/// Starts `panel`'s settle over: the question stands inactive for a full
/// [`BAR_SETTLE`] from now, as for a key of a typing run it swallowed.
pub(super) fn restart_settle(panel: SettlingPanel) {
    SETTLES.with(|settles| {
        if let Some(settle) = settles.borrow_mut().get_mut(&panel) {
            settle.since = keyboard_now();
            settle.enabled = Enabled::Not;
        }
    });
}

/// Shows `question` on `panel` settled from the start: a file dialog the
/// person's own click or shortcut opened takes input at once, and no press
/// the broker numbered before it is held against it.
pub(super) fn arrive_settled(panel: SettlingPanel, question: SettlingQuestion) {
    let now = keyboard_now();
    SETTLES.with(|settles| {
        settles.borrow_mut().insert(
            panel,
            Settle {
                question,
                since: now.checked_sub(BAR_SETTLE).unwrap_or(now),
                enabled: Enabled::Shown(0),
            },
        );
    });
}

pub(super) fn forget_question(panel: SettlingPanel, forget: impl FnOnce(SettlingQuestion) -> bool) {
    SETTLES.with(|settles| {
        let mut settles = settles.borrow_mut();
        if settles
            .get(&panel)
            .is_some_and(|settle| forget(settle.question))
        {
            settles.remove(&panel);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUESTION: SettlingQuestion = (0, 7);

    fn reset() {
        EXCHANGE.with(|exchange| exchange.set(Exchange::default()));
        SETTLES.with(|settles| settles.borrow_mut().clear());
        fix_keyboard_clock(keyboard_now());
    }

    /// Shows `QUESTION`, lets it settle and composes it enabled in one
    /// request, as the wake-up at its settling's end does.
    fn compose_enabled(previous_adopted_at: Option<u64>) {
        request_began(previous_adopted_at, None);
        assert!(settle_wait(SettlingPanel::ConsentRoute, Some(QUESTION)).is_some());
        fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
        request_began(previous_adopted_at, None);
        assert!(settle_wait(SettlingPanel::ConsentRoute, Some(QUESTION)).is_none());
    }

    fn press(previous_adopted_at: Option<u64>, number: Option<u64>) -> bool {
        request_began(previous_adopted_at, number);
        press_swallowed(SettlingPanel::ConsentRoute, Some(QUESTION))
    }

    #[test]
    fn a_press_while_the_question_settles_is_swallowed_numbered_or_not() {
        reset();
        request_began(None, None);
        assert!(settle_wait(SettlingPanel::ConsentRoute, Some(QUESTION)).is_some());
        assert!(press(Some(1), Some(2)));
        assert!(press(Some(2), None));
    }

    #[test]
    fn a_press_is_judged_by_where_the_broker_numbering_stood_when_the_answers_appeared() {
        reset();
        compose_enabled(Some(3));
        // The next request says the enabled answer was adopted with presses up
        // to 5 numbered.
        assert!(press(Some(5), Some(4)), "a press made before was taken");
        assert!(press(Some(6), Some(5)), "a press made before was taken");
        assert!(!press(Some(7), Some(6)), "a press made after was refused");
    }

    /// Until the desktop learns where the numbering stood, it cannot tell, so
    /// a numbered press in the very request that enables the answers is
    /// swallowed.
    #[test]
    fn a_press_before_the_adoption_is_known_is_swallowed() {
        reset();
        compose_enabled(Some(3));
        // The same request composing the answers enabled carries a press.
        EXCHANGE.with(|exchange| {
            let mut current = exchange.get();
            current.press = Some(9);
            exchange.set(current);
        });
        assert!(press_swallowed(SettlingPanel::ConsentRoute, Some(QUESTION)));
    }

    /// An answer the broker did not adopt never reached the screen: the next
    /// answer composing the question enabled is the first, and only presses
    /// numbered after its adoption answer.
    #[test]
    fn an_answer_the_broker_did_not_adopt_shows_nothing() {
        reset();
        compose_enabled(Some(3));
        // The enabled answer was discarded; this request composes it again.
        request_began(None, None);
        assert!(settle_wait(SettlingPanel::ConsentRoute, Some(QUESTION)).is_none());
        assert!(press(Some(8), Some(8)), "a press made before was taken");
        assert!(!press(Some(9), Some(9)), "a press made after was refused");
    }

    #[test]
    fn an_unnumbered_press_answers_once_the_question_settled() {
        reset();
        compose_enabled(Some(3));
        assert!(!press(Some(5), None));
    }

    /// A different question, or the same one shown again after it was
    /// covered, settles anew.
    #[test]
    fn another_question_settles_anew() {
        reset();
        compose_enabled(Some(3));
        assert!(!press(Some(5), Some(6)));
        request_began(Some(6), None);
        assert!(settle_wait(SettlingPanel::ConsentRoute, Some((0, 8))).is_some());
        assert!(settle_wait(SettlingPanel::ConsentRoute, None).is_none());
        assert!(settle_wait(SettlingPanel::ConsentRoute, Some(QUESTION)).is_some());
    }

    /// A touch going down, a pen tip touching down and a pen button pressed
    /// carry the broker's number of the press; nothing else a touch or a pen
    /// sends does, nor a press a remote session made.
    #[test]
    fn touch_and_pen_presses_carry_their_broker_number() {
        use seeddesk_core::desktop_protocol::{
            DesktopTabletChange, DesktopTabletEvent, InputCancelReason, InputRoutingEvent,
            ShellInputTarget, ShellTouchChange, ShellTouchEvent, TabletToolAxes,
        };
        let time = InputTime {
            epoch: 1,
            micros: 10,
        };
        let target = ShellInputTarget::Scene { epoch: 3 };
        let position = Point { x: 4.0, y: 5.0 };
        let touch = |change, press_sequence| DesktopEvent::InputRouting {
            input: InputRoutingEvent::Touch {
                input: ShellTouchEvent {
                    device: 7,
                    target,
                    time,
                    change,
                    press_sequence,
                },
            },
        };
        let pen = |change, press_sequence| DesktopEvent::InputRouting {
            input: InputRoutingEvent::Tablet {
                target,
                input: Box::new(DesktopTabletEvent {
                    device: 7,
                    tool: 1,
                    time,
                    change,
                    press_sequence,
                }),
            },
        };
        assert_eq!(
            numbered_press(&touch(
                ShellTouchChange::Down {
                    contact: 0,
                    position
                },
                Some(11)
            )),
            Some(11)
        );
        assert_eq!(
            numbered_press(&pen(DesktopTabletChange::Tip { down: true }, Some(12))),
            Some(12)
        );
        assert_eq!(
            numbered_press(&pen(
                DesktopTabletChange::Button {
                    button: 331,
                    state: DesktopPointerButtonState::Pressed,
                },
                Some(13)
            )),
            Some(13)
        );
        for change in [
            ShellTouchChange::Motion {
                contact: 0,
                position,
            },
            ShellTouchChange::Up { contact: 0 },
            ShellTouchChange::Cancel {
                contact: 0,
                reason: InputCancelReason::LostContact,
            },
            ShellTouchChange::Frame,
        ] {
            assert_eq!(numbered_press(&touch(change, Some(14))), None, "{change:?}");
        }
        for change in [
            DesktopTabletChange::Tip { down: false },
            DesktopTabletChange::Button {
                button: 331,
                state: DesktopPointerButtonState::Released,
            },
            DesktopTabletChange::Axes {
                axes: TabletToolAxes::default(),
            },
        ] {
            assert_eq!(numbered_press(&pen(change, Some(15))), None, "{change:?}");
        }
        let remote = DesktopEvent::RemoteInput {
            input: 1,
            payload: Box::new(touch(
                ShellTouchChange::Down {
                    contact: 0,
                    position,
                },
                Some(16),
            )),
        };
        assert_eq!(numbered_press(&remote), None);
    }

    /// Mouse-keys pointer presses carry the keypad key's broker press number rather than their own
    /// synthetic hand-separation count; releases and remote-session presses carry none.
    #[test]
    fn a_mouse_keys_press_carries_the_number_of_its_key() {
        let button = |origin, state| DesktopEvent::PointerButton {
            origin,
            position: Point { x: 4.0, y: 5.0 },
            button: PRIMARY_POINTER_BUTTON,
            state,
            source_time: InputTime {
                epoch: u64::MAX,
                micros: 10,
            },
            press_sequence: u64::MAX - 1,
            target_window: None,
        };
        let keypad = |key_press| PointerButtonOrigin::MouseKeys { key_press };
        use DesktopPointerButtonState::{Pressed, Released};
        assert_eq!(numbered_press(&button(keypad(Some(11)), Pressed)), Some(11));
        assert_eq!(numbered_press(&button(keypad(None), Pressed)), None);
        assert_eq!(numbered_press(&button(keypad(Some(11)), Released)), None);
        assert_eq!(
            numbered_press(&button(PointerButtonOrigin::Synthesized, Pressed)),
            None
        );
        let remote = DesktopEvent::RemoteInput {
            input: 1,
            payload: Box::new(button(PointerButtonOrigin::Synthesized, Pressed)),
        };
        assert_eq!(numbered_press(&remote), None);
    }
}
