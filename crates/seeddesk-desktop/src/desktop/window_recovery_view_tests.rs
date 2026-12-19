use super::*;
use seeddesk_core::{
    clock::harness::HarnessClock,
    desktop_protocol::{WindowProbeOutcome, WindowRecoveryUnavailable},
};

fn reset_views() {
    RECOVERY_VIEWS.with(|views| *views.borrow_mut() = RecoveryViews::default());
}

fn rect(x: i32, y: i32, width: i32, height: i32) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

fn force_quit_action(press: &WindowRecoveryPress) -> DesktopAction {
    DesktopAction::RequestWindow {
        window: press.window,
        request: WindowRequest::ForceQuit {
            client_connection: press.connection,
        },
    }
}

struct Fixture {
    _directory: tempfile::TempDir,
    clock: &'static HarnessClock,
    state: DesktopState,
}

impl Fixture {
    fn new(phase: WindowRecoveryPhase) -> Self {
        reset_views();
        let directory = tempfile::tempdir().unwrap();
        let clock = HarnessClock::install(directory.path());
        let mut state = crate::desktop::tests::click_focus_state();
        state.generation_state = serde_json::to_value(GenerationState::default())
            .unwrap()
            .into();
        state.windows[0].client_connection = 40;
        let window = state.windows[0].id;
        let _ = track_window_closes(
            &mut state,
            DesktopAction::RequestWindow {
                window,
                request: WindowRequest::Close,
            },
        );
        update_generation_state(&mut state, |generation| {
            let recovery = &mut generation.window_recovery.windows[0];
            recovery.phase = phase;
            recovery.force_quit_available = true;
        });
        Self {
            _directory: directory,
            clock,
            state,
        }
    }

    fn card(&self) -> WindowRecoveryCard {
        window_recovery_cards(&self.state).remove(0)
    }

    fn aim(&mut self, control: WindowRecoveryControl) {
        let card = self.card();
        let rectangle = if control == WindowRecoveryControl::Dismiss {
            card.dismiss.unwrap()
        } else {
            card.buttons
                .iter()
                .find(|(offered, _)| *offered == control)
                .unwrap()
                .1
        };
        self.state.pointer = Point {
            x: f64::from(rectangle.x + rectangle.width / 2),
            y: f64::from(rectangle.y + rectangle.height / 2),
        };
    }

    fn settled_press(&mut self, control: WindowRecoveryControl) -> WindowRecoveryPress {
        self.card();
        self.clock.advance(WINDOW_RECOVERY_SETTLE);
        self.aim(control);
        window_recovery_press_at(&self.state).expect("the visible control has settled")
    }

    fn next_wake(&mut self) -> Option<u64> {
        self.state.wake_after_micros = None;
        schedule_window_recovery_view_wake(&mut self.state);
        self.state.wake_after_micros
    }

    fn set_force_quit(&mut self, available: bool) {
        update_generation_state(&mut self.state, |generation| {
            generation.window_recovery.windows[0].force_quit_available = available;
        });
    }
}

#[test]
fn unavailable_close_shows_reason_and_retry_without_an_earlier_card() {
    seeddesk_test_seal::seal_test!();
    let mut fixture = Fixture::new(WindowRecoveryPhase::Checking {
        deadline_micros: u64::MAX,
    });
    assert!(window_recovery_cards(&fixture.state).is_empty());
    let recovery = generation_state(&fixture.state).window_recovery.windows[0].clone();
    note_window_probe(
        &mut fixture.state,
        recovery.window,
        recovery.client_connection,
        recovery.token,
        WindowProbeOutcome::Unavailable {
            reason: WindowRecoveryUnavailable::Unsupported,
        },
    );
    let card = fixture.card();
    assert_eq!(card.heading, "Could not check the program");
    assert!(card.spoken().contains("cannot be checked or ended"));
    assert_eq!(
        card.buttons
            .iter()
            .map(|(control, _)| *control)
            .collect::<Vec<_>>(),
        vec![WindowRecoveryControl::Retry]
    );
    fixture.aim(WindowRecoveryControl::Retry);
    assert_eq!(
        window_recovery_nodes(&fixture.state).unwrap()[0].label,
        card.heading,
        "inspection must not call an unavailable check unresponsive"
    );
    assert!(window_recovery_press_at(&fixture.state).is_none());
    let press = fixture.settled_press(WindowRecoveryControl::Retry);
    assert_eq!(
        dispatch_window_recovery_press(&mut fixture.state, press),
        desktop_actions([
            DesktopAction::RequestWindow {
                window: recovery.window,
                request: WindowRequest::Close,
            },
            DesktopAction::RequestWindow {
                window: recovery.window,
                request: WindowRequest::Probe {
                    token: recovery.token + 1,
                },
            },
        ])
    );
}

#[test]
fn held_retry_cannot_close_a_responded_checking_or_no_reply_episode() {
    seeddesk_test_seal::seal_test!();
    let mut fixture = Fixture::new(WindowRecoveryPhase::Refused {
        reason: WindowRecoveryUnavailable::PermissionDenied,
    });
    let press = fixture.settled_press(WindowRecoveryControl::Retry);
    for phase in [
        WindowRecoveryPhase::Responded,
        WindowRecoveryPhase::Checking {
            deadline_micros: u64::MAX,
        },
        WindowRecoveryPhase::NoReply,
    ] {
        update_generation_state(&mut fixture.state, |generation| {
            generation.window_recovery.windows[0].phase = phase.clone();
        });
        fixture.card();
        fixture.clock.advance(WINDOW_RECOVERY_SETTLE);
        assert_eq!(
            dispatch_window_recovery_press(&mut fixture.state, press.clone()),
            DesktopAction::None,
            "the same episode no longer offers Retry"
        );
        assert_eq!(
            generation_state(&fixture.state).window_recovery.windows[0].phase,
            phase
        );
    }
}

#[test]
fn recovery_release_rechecks_settling_liveness_visibility_and_exact_control() {
    seeddesk_test_seal::seal_test!();
    let mut fixture = Fixture::new(WindowRecoveryPhase::NoReply);
    let baseline = fixture.state.clone();
    for change in 0..9 {
        fixture.state = baseline.clone();
        reset_views();
        let card = fixture.card();
        let early = WindowRecoveryPress {
            window: card.window,
            connection: card.connection,
            token: card.token,
            control: WindowRecoveryControl::ForceQuit,
            rectangle: card.buttons[1].1,
        };
        assert_eq!(
            dispatch_window_recovery_press(&mut fixture.state, early),
            DesktopAction::None
        );
        let mut press = fixture.settled_press(WindowRecoveryControl::ForceQuit);
        match change {
            0 => fixture.state.windows[0].mapped = false,
            1 => fixture.state.windows[0].client_connection += 1,
            2 => {
                fixture.state.windows.remove(0);
            }
            3 => establish_lock_curtain(&mut fixture.state),
            4 | 5 => {
                update_generation_state(&mut fixture.state, |generation| {
                    generation.desktops.windows.insert(
                        press.window,
                        VirtualDesktopWindow {
                            minimized: change == 4,
                            desktop: if change == 5 { 1 } else { 0 },
                            ..VirtualDesktopWindow::default()
                        },
                    );
                });
            }
            6 => {
                press.token += 1;
            }
            7 => {
                fixture.set_force_quit(false);
                fixture.card();
                fixture.clock.advance(WINDOW_RECOVERY_SETTLE);
            }
            8 => {
                let dismiss = WindowRecoveryPress {
                    control: WindowRecoveryControl::Dismiss,
                    rectangle: fixture.card().dismiss.unwrap(),
                    ..press.clone()
                };
                assert_eq!(
                    dispatch_window_recovery_press(&mut fixture.state, dismiss),
                    DesktopAction::None
                );
            }
            _ => unreachable!(),
        };
        assert_eq!(
            dispatch_window_recovery_press(&mut fixture.state, press),
            DesktopAction::None,
            "changed admission {change} must not end the program"
        );
        assert!(!matches!(
            generation_state(&fixture.state).window_recovery.windows[0].phase,
            WindowRecoveryPhase::Ending
        ));
    }
    fixture.state = baseline;
    reset_views();
    fixture.state.pointer = Point { x: 790.0, y: 580.0 };
    assert!(!window_recovery_takes_press(&fixture.state));
    let press = fixture.settled_press(WindowRecoveryControl::ForceQuit);
    assert_eq!(
        dispatch_window_recovery_press(&mut fixture.state, press.clone()),
        force_quit_action(&press)
    );
}

#[test]
fn wait_and_hidden_cards_restart_settling_and_wake_only_until_the_deadline() {
    seeddesk_test_seal::seal_test!();
    let mut fixture = Fixture::new(WindowRecoveryPhase::NoReply);
    let wait = fixture.settled_press(WindowRecoveryControl::Wait);
    assert_eq!(
        dispatch_window_recovery_press(&mut fixture.state, wait.clone()),
        DesktopAction::RequestWindow {
            window: wait.window,
            request: WindowRequest::Probe { token: wait.token },
        }
    );
    assert_eq!(fixture.card().heading, "Waiting for an answer");
    fixture
        .clock
        .advance(Duration::from_micros(WINDOW_PROBE_WAIT_MICROS));
    settle_window_recovery(&mut fixture.state);
    assert!(
        !fixture.card().settled,
        "Wait must not reuse the old NoReply timestamp"
    );
    RECOVERY_VIEWS.with(|views| assert_eq!(views.borrow().appeared.len(), 1));
    assert_eq!(fixture.next_wake(), Some(500_000));
    fixture
        .clock
        .advance(WINDOW_RECOVERY_SETTLE - Duration::from_micros(1));
    fixture.aim(WindowRecoveryControl::Wait);
    assert!(window_recovery_press_at(&fixture.state).is_none());
    fixture.clock.advance(Duration::from_micros(1));
    assert!(window_recovery_press_at(&fixture.state).is_some());
    assert_eq!(fixture.next_wake(), None, "a settled card does not poll");

    update_generation_state(&mut fixture.state, |generation| {
        generation.desktops.windows.insert(
            wait.window,
            VirtualDesktopWindow {
                minimized: true,
                ..VirtualDesktopWindow::default()
            },
        );
    });
    assert!(window_recovery_cards(&fixture.state).is_empty());
    update_generation_state(&mut fixture.state, |generation| {
        generation
            .desktops
            .windows
            .get_mut(&wait.window)
            .unwrap()
            .minimized = false;
    });
    assert!(!fixture.card().settled);
    schedule_window_recovery_view_wake(&mut fixture.state);
    assert_eq!(fixture.state.wake_after_micros, Some(500_000));
    fixture.clock.advance(WINDOW_RECOVERY_SETTLE);
    assert!(fixture.card().settled);
    fixture.set_force_quit(false);
    fixture.card();
    fixture.clock.advance(WINDOW_RECOVERY_SETTLE);
    fixture.set_force_quit(true);
    assert!(
        !fixture.card().settled,
        "new Force quit authority gets a fresh settling interval"
    );
}

#[test]
fn long_titles_keep_messages_and_actions_in_view_and_reader_facts_complete() {
    seeddesk_test_seal::seal_test!();
    let mut fixture = Fixture::new(WindowRecoveryPhase::NoReply);
    struct Restore(seeddesk_ui::appearance::Snapshot);
    impl Drop for Restore {
        fn drop(&mut self) {
            seeddesk_ui::appearance::adopt(self.0.clone());
        }
    }
    let _restore = Restore(seeddesk_ui::appearance::current());
    let title = format!(
        "  {}END_OF_FULL_TITLE\n",
        "Quarterly α report — ".repeat(1000)
    );
    fixture.state.windows[0].title = title.clone();
    for percent in [100, 130] {
        let mut appearance = seeddesk_ui::appearance::Snapshot::default();
        appearance.preferences.text_size = seeddesk_ui::appearance::TextSize::from_percent(percent);
        seeddesk_ui::appearance::adopt(appearance);
        let card = fixture.card();
        let area = work_area(shell_outputs(&fixture.state)[card.output]);
        assert!(card.panel.y >= area.y && card.panel.bottom() <= area.bottom());
        assert!(card.caption.last().unwrap().ends_with(LABEL_CUT_MARK));
        assert!(card
            .note
            .join(" ")
            .contains("unsaved work in them is lost."));
        for (_, button) in &card.buttons {
            assert!(button.y >= area.y && button.bottom() <= area.bottom());
            assert!(button.y >= card.text.bottom());
        }
        let spoken = window_recovery_reader_facts(
            &fixture.state,
            &WidgetRegion::logical(card.text),
            "label",
        )
        .unwrap();
        assert!(
            spoken.contains(&title),
            "reader facts retain the complete original title"
        );
        assert!(spoken.contains(&card.spoken_note));
    }
}

fn inside(inner: Rect, outer: Rect) -> bool {
    inner.x >= outer.x
        && inner.y >= outer.y
        && inner.right() <= outer.right()
        && inner.bottom() <= outer.bottom()
}

fn assert_controls_inside(card: &WindowRecoveryCard, case: &str) {
    assert!(card.dismiss.is_some(), "{case}: Dismiss is offered");
    assert_eq!(card.buttons.len(), 2, "{case}: both actions are offered");
    for (control, rectangle) in card.controls() {
        assert!(
            inside(rectangle, card.panel),
            "{case}: {control:?} at {rectangle:?} must stand inside the panel {:?}",
            card.panel
        );
    }
    for pair in card.buttons.windows(2) {
        assert!(pair[0].1.right() <= pair[1].1.x, "{case}: actions overlap");
    }
    assert!(card.text.width >= 1, "{case}: the heading keeps some room");
}

#[test]
fn narrow_work_areas_keep_the_card_whole_and_every_control_inside_it() {
    seeddesk_test_seal::seal_test!();
    let _fixture = Fixture::new(WindowRecoveryPhase::NoReply);
    let lay_out = |target: Rect, area: Rect, bound: Rect| {
        lay_out_card(
            0,
            (1, 40, 1),
            target,
            (area, bound),
            "Not responding",
            "A window with a title",
            "It did not answer when asked to close.",
            &[
                WindowRecoveryControl::Wait,
                WindowRecoveryControl::ForceQuit,
            ],
            true,
        )
    };
    let bound = rect(0, 0, 800, 568);
    let target = rect(100, 50, 300, 300);
    // A program's panel reserving all but a sliver of the work area once
    // inverted the placement bounds; the card now falls back to the output.
    for width in (1..=33).chain([0, -5]) {
        for x in [0, 400, 799] {
            let area = rect(x, 0, width, 568);
            let card = lay_out(target, area, bound);
            let case = format!("work area {area:?}");
            assert_controls_inside(&card, &case);
            assert!(inside(card.panel, bound), "{case}: {:?}", card.panel);
        }
    }
    // A work area exactly as wide as the controls with margins keeps them in
    // the card, without falling back.
    let content = lay_out(target, rect(0, 0, 1, 568), bound).panel.width;
    let area = rect(200, 0, content + WINDOW_RECOVERY_MARGIN * 2, 568);
    let card = lay_out(target, area, bound);
    assert_controls_inside(&card, "a work area just wide enough");
    assert_eq!(card.panel.x, area.x + WINDOW_RECOVERY_MARGIN);
    let card = lay_out(
        target,
        Rect {
            height: 20,
            ..bound
        },
        bound,
    );
    assert_controls_inside(&card, "a short work area");
    assert!(inside(card.panel, bound));
    // An output narrower or shorter than the controls themselves keeps them
    // whole and inside the panel, from the output's corner.
    for narrow in [
        rect(50, 10, 60, 568),
        rect(50, 10, 800, 30),
        rect(50, 10, 1, 1),
    ] {
        let card = lay_out(target, narrow, narrow);
        let case = format!("output {narrow:?}");
        assert_controls_inside(&card, &case);
        assert!(
            card.panel.x >= narrow.x && card.panel.y >= narrow.y,
            "{case}"
        );
    }
}

#[test]
fn a_tiny_output_shows_a_usable_card_instead_of_failing() {
    seeddesk_test_seal::seal_test!();
    let mut fixture = Fixture::new(WindowRecoveryPhase::NoReply);
    for width in [1, 20, 32, 33, 60] {
        fixture.state.outputs = vec![rect(0, 0, width, 600)];
        let card = fixture.card();
        assert_controls_inside(&card, &format!("output width {width}"));
        let press = fixture.settled_press(WindowRecoveryControl::ForceQuit);
        assert_eq!(press.control, WindowRecoveryControl::ForceQuit);
    }
}

#[test]
fn a_retitle_that_moves_force_quit_makes_it_wait_and_takes_the_clicks_meanwhile() {
    seeddesk_test_seal::seal_test!();
    let mut fixture = Fixture::new(WindowRecoveryPhase::NoReply);
    let held = fixture.settled_press(WindowRecoveryControl::ForceQuit);
    let before = fixture.card();
    assert!(before.settled);
    fixture.state.windows[0].title = "A program that retitles its window while it hangs ".repeat(4);
    let after = fixture.card();
    let moved = after.buttons[1].1;
    assert_ne!(
        moved, before.buttons[1].1,
        "the wrapped title moves Force quit"
    );
    assert_eq!(after.dismiss, before.dismiss, "Dismiss stands where it was");
    assert!(!after.ready(WindowRecoveryControl::ForceQuit));
    assert!(!after.ready(WindowRecoveryControl::Wait));
    assert!(after.ready(WindowRecoveryControl::Dismiss));
    assert!(!after.settled);

    // The press held from before the move never ends the program, even once
    // the moved control has settled.
    assert_eq!(
        dispatch_window_recovery_press(&mut fixture.state, held.clone()),
        DesktopAction::None
    );

    fixture.aim(WindowRecoveryControl::ForceQuit);
    let nodes = window_recovery_nodes(&fixture.state).unwrap();
    assert_eq!(nodes.last().unwrap().label, "Force quit");
    assert!(
        !nodes.last().unwrap().interactive,
        "inspection shows it disabled"
    );
    assert!(window_recovery_press_at(&fixture.state).is_none());
    assert!(
        window_recovery_takes_press(&fixture.state),
        "a click on the moved control is consumed, never passed to the window"
    );
    assert!(!matches!(
        shell_button_at(&fixture.state),
        Some(ShellButtonTarget::WindowRecovery(_))
    ));
    let early = WindowRecoveryPress {
        rectangle: moved,
        ..held.clone()
    };
    assert_eq!(
        dispatch_window_recovery_press(&mut fixture.state, early.clone()),
        DesktopAction::None
    );
    assert_eq!(fixture.next_wake(), Some(500_000));

    // Repeated looks at the same moved layout keep the original deadline.
    fixture
        .clock
        .advance(WINDOW_RECOVERY_SETTLE - Duration::from_micros(1));
    assert!(window_recovery_press_at(&fixture.state).is_none());
    assert_eq!(
        fixture.next_wake(),
        Some(1_u64.max(MIN_DESKTOP_WAKE_MICROS)),
        "the wake follows the moved control's own deadline"
    );
    fixture.clock.advance(Duration::from_micros(1));
    assert_eq!(
        dispatch_window_recovery_press(&mut fixture.state, held),
        DesktopAction::None,
        "a press made where Force quit used to stand still acts on nothing"
    );
    let press = window_recovery_press_at(&fixture.state).expect("Force quit has settled");
    assert_eq!(press, early);
    assert_eq!(fixture.next_wake(), None, "a settled card does not poll");

    // The person moving the window carries the card along, usable.
    fixture.state.windows[0].rectangle.x += 40;
    let carried = fixture.card();
    assert_ne!(carried.buttons[1].1, moved);
    assert!(carried.settled);
    assert_eq!(
        dispatch_window_recovery_press(
            &mut fixture.state,
            WindowRecoveryPress {
                rectangle: carried.buttons[1].1,
                ..press
            }
        ),
        force_quit_action(&early)
    );
}

fn show_notification_popups(state: &mut DesktopState, count: u32) {
    let output = notification_output(state);
    for id in 1..=count {
        let notification = notifications::PublishedNotification {
            key: notifications::NotificationKey {
                instance: "0123456789abcdef0123456789abcdef".to_owned(),
                id,
            },
            app_name: "Example application".to_owned(),
            desktop_entry: Some("example".to_owned()),
            summary: "A notification over the card".to_owned(),
            body: "It stands above the recovery card.".to_owned(),
            urgency: 1,
            icon: None,
            actions: Vec::new(),
        };
        update_generation_state(state, |generation| {
            let arrived = generation.clock;
            let retired = generation.notifications.accept(
                notifications::NotificationEvent::Notify {
                    notification,
                    fresh: true,
                },
                output,
                arrived,
                false,
                false,
                false,
            );
            assert!(retired.is_empty());
        });
    }
}

fn covered_point(state: &DesktopState, rectangle: Rect) -> Point {
    notification_popup_layouts(state)
        .iter()
        .find_map(|popup| {
            let panel = popup.card.panel;
            let x = rectangle.x.max(panel.x);
            let y = rectangle.y.max(panel.y);
            let right = rectangle.right().min(panel.right());
            let bottom = rectangle.bottom().min(panel.bottom());
            (x < right && y < bottom).then(|| Point {
                x: f64::from(x + right) / 2.0,
                y: f64::from(y + bottom) / 2.0,
            })
        })
        .expect("a popup covers the control")
}

#[test]
fn a_notification_popup_over_a_recovery_card_takes_the_clicks_it_covers() {
    seeddesk_test_seal::seal_test!();
    let mut fixture = Fixture::new(WindowRecoveryPhase::NoReply);
    // The window stands under the top-right corner, where popups stack.
    fixture.state.windows[0].rectangle = rect(380, 0, 420, 400);
    fixture.settled_press(WindowRecoveryControl::ForceQuit);
    // Held before any popup arrived, then covered: the release finds the
    // popup, so it ends nothing.
    assert_eq!(
        press_shell_button(&fixture.state),
        Some(PressedShellButton::Ordinary)
    );
    show_notification_popups(&mut fixture.state, 3);
    let card = fixture.card();
    assert!(card.settled);
    fixture.state.pointer = covered_point(&fixture.state, card.buttons[1].1);
    assert!(card.buttons[1].1.contains(fixture.state.pointer));
    assert!(
        window_recovery_press_at(&fixture.state).is_some(),
        "the covered control itself is ready"
    );
    assert!(!matches!(
        release_shell_button(&fixture.state),
        Some(ShellButtonTarget::WindowRecovery(_))
    ));

    for control in [
        WindowRecoveryControl::Wait,
        WindowRecoveryControl::ForceQuit,
        WindowRecoveryControl::Dismiss,
    ] {
        let rectangle = card
            .controls()
            .find(|(offered, _)| *offered == control)
            .unwrap()
            .1;
        fixture.state.pointer = covered_point(&fixture.state, rectangle);
        let inspection = shell_widget_inspection(&fixture.state).unwrap();
        assert!(
            inspection
                .nodes
                .iter()
                .all(|node| !node.sources.contains(&WINDOW_RECOVERY_DRAW.source())),
            "{control:?}: the point provider reports the popup, not the card beneath"
        );
        assert!(inspection
            .nodes
            .iter()
            .any(|node| node.sources.contains(&NOTIFICATION_POPUP_DRAW.source())));
        assert!(!matches!(
            shell_button_at(&fixture.state),
            Some(ShellButtonTarget::WindowRecovery(_))
        ));
        press_shell_button(&fixture.state);
        assert!(!matches!(
            release_shell_button(&fixture.state),
            Some(ShellButtonTarget::WindowRecovery(_))
        ));
        // The press itself lands on the popup, which consumes it before the
        // card could.
        let mut pressed = fixture.state.clone();
        assert!(notification_hit_at(&pressed).is_some());
        let _ = handle_pointer_press(&mut pressed, None, PRIMARY_POINTER_BUTTON, true);
        assert!(!matches!(
            generation_state(&pressed).window_recovery.windows[0].phase,
            WindowRecoveryPhase::Ending
        ));
        RECOVERY_VIEWS.with(|views| {
            assert!(
                views.borrow().dismissed.is_empty(),
                "{control:?}: nothing dismissed"
            )
        });
    }
}
