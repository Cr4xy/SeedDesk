use super::*;
use crate::desktop::tests::click_focus_state;

fn state() -> DesktopState {
    let mut state = click_focus_state();
    state.generation_state = serde_json::to_value(GenerationState::default())
        .unwrap()
        .into();
    state.windows[0].client_connection = 40;
    state.windows[1].client_connection = 50;
    state
}

fn close(window: u64) -> DesktopAction {
    DesktopAction::RequestWindow {
        window,
        request: WindowRequest::Close,
    }
}

fn recovery(state: &DesktopState) -> WindowRecovery {
    generation_state(state).window_recovery.windows[0].clone()
}

#[test]
fn only_an_admitted_close_probes_and_deadlines_do_not_follow_redraws() {
    let mut state = state();
    let window = state.windows[0].id;
    assert_eq!(
        track_window_closes_at(&mut state, DesktopAction::None, 0),
        DesktopAction::None
    );
    assert!(generation_state(&state).window_recovery.windows.is_empty());
    let action = track_window_closes_at(&mut state, close(window), 100);
    let token = recovery(&state).token;
    assert_eq!(
        action,
        desktop_actions([
            close(window),
            DesktopAction::RequestWindow {
                window,
                request: WindowRequest::Probe { token }
            }
        ])
    );
    note_window_probe(
        &mut state,
        window,
        40,
        token,
        WindowProbeOutcome::Sent {
            force_quit_available: true,
        },
    );
    let mut model = generation_state(&state).window_recovery.clone();
    let live = live_targets(&state);
    model.settle(&live, 100 + WINDOW_PROBE_WAIT_MICROS - 1);
    assert!(matches!(
        model.windows[0].phase,
        WindowRecoveryPhase::Checking { .. }
    ));
    model.settle(&live, 100 + WINDOW_PROBE_WAIT_MICROS);
    assert_eq!(model.windows[0].phase, WindowRecoveryPhase::NoReply);
    // A second close cannot allocate a new outstanding token or postpone it.
    assert_eq!(
        track_window_closes_at(&mut state, close(window), 200),
        close(window)
    );
    assert_eq!(recovery(&state).token, token);
}

#[test]
fn replies_match_all_three_identities_and_wait_retains_the_original_ping() {
    let mut state = state();
    let window = state.windows[0].id;
    track_window_closes_at(&mut state, close(window), 0);
    let token = recovery(&state).token;
    for (id, connection, reply_token) in [
        (window + 99, 40, token),
        (window, 41, token),
        (window, 40, token + 1),
    ] {
        note_window_probe(
            &mut state,
            id,
            connection,
            reply_token,
            WindowProbeOutcome::Responded,
        );
        assert!(matches!(
            recovery(&state).phase,
            WindowRecoveryPhase::Checking { .. }
        ));
    }
    update_generation_state(&mut state, |g| {
        g.window_recovery.windows[0].phase = WindowRecoveryPhase::NoReply
    });
    let wait = wait_for_window_at(&mut state, window, 40, 8_000_000);
    assert_eq!(
        wait,
        DesktopAction::RequestWindow {
            window,
            request: WindowRequest::Probe { token }
        }
    );
    assert_eq!(
        recovery(&state).phase,
        WindowRecoveryPhase::Checking {
            deadline_micros: 13_000_000
        }
    );
    note_window_probe(&mut state, window, 40, token, WindowProbeOutcome::Responded);
    assert_eq!(recovery(&state).phase, WindowRecoveryPhase::Responded);
    assert_eq!(
        force_quit_unresponsive_window(&mut state, window, 40),
        DesktopAction::None
    );
}

#[test]
fn force_quit_needs_no_reply_support_and_the_same_still_live_target() {
    let mut state = state();
    let window = state.windows[0].id;
    track_window_closes_at(&mut state, close(window), 0);
    let token = recovery(&state).token;
    assert_eq!(
        force_quit_unresponsive_window(&mut state, window, 40),
        DesktopAction::None
    );
    note_window_probe(
        &mut state,
        window,
        40,
        token,
        WindowProbeOutcome::Sent {
            force_quit_available: true,
        },
    );
    assert_eq!(
        force_quit_unresponsive_window(&mut state, window, 40),
        DesktopAction::None
    );
    update_generation_state(&mut state, |g| {
        g.window_recovery.windows[0].phase = WindowRecoveryPhase::NoReply
    });
    assert_eq!(
        force_quit_unresponsive_window(&mut state, window, 41),
        DesktopAction::None
    );
    state.windows[0].mapped = false;
    assert_eq!(
        force_quit_unresponsive_window(&mut state, window, 40),
        DesktopAction::None
    );
    state.windows[0].mapped = true;
    assert_eq!(
        force_quit_unresponsive_window(&mut state, window, 40),
        DesktopAction::RequestWindow {
            window,
            request: WindowRequest::ForceQuit {
                client_connection: 40
            }
        }
    );
    assert_eq!(
        force_quit_unresponsive_window(&mut state, window, 40),
        DesktopAction::None
    );
    note_window_force_quit(&mut state, window, 41, WindowForceQuitOutcome::Sent);
    assert_eq!(recovery(&state).phase, WindowRecoveryPhase::Ending);
    note_window_force_quit(
        &mut state,
        window,
        40,
        WindowForceQuitOutcome::Unavailable {
            reason: WindowRecoveryUnavailable::PermissionDenied,
        },
    );
    assert_eq!(
        recovery(&state).phase,
        WindowRecoveryPhase::Refused {
            reason: WindowRecoveryUnavailable::PermissionDenied
        }
    );
}

#[test]
fn unsupported_checks_stay_honest_and_vanished_connections_retire_recovery() {
    let mut state = state();
    let window = state.windows[0].id;
    track_window_closes_at(&mut state, close(window), 0);
    let token = recovery(&state).token;
    note_window_probe(
        &mut state,
        window,
        40,
        token,
        WindowProbeOutcome::Unavailable {
            reason: WindowRecoveryUnavailable::Unsupported,
        },
    );
    assert_eq!(
        recovery(&state).phase,
        WindowRecoveryPhase::Unavailable {
            reason: WindowRecoveryUnavailable::Unsupported
        }
    );
    assert_eq!(
        force_quit_unresponsive_window(&mut state, window, 40),
        DesktopAction::None
    );
    let mut model = generation_state(&state).window_recovery.clone();
    state.windows[0].client_connection = 41;
    model.settle(&live_targets(&state), u64::MAX);
    assert!(model.windows.is_empty());
}

#[test]
fn recovery_round_trips_and_never_overfills_an_existing_action_batch() {
    let mut state = state();
    let window = state.windows[0].id;
    let full = desktop_actions((0..MAX_DESKTOP_ACTIONS).map(|_| close(window)));
    assert_eq!(track_window_closes_at(&mut state, full.clone(), 0), full);
    assert!(generation_state(&state).window_recovery.windows.is_empty());
    track_window_closes_at(&mut state, close(window), 0);
    let mut generation = (*generation_state(&state)).clone();
    assert!(validate_window_recovery(&generation).is_ok());
    assert_eq!(
        serde_json::from_value::<WindowRecoveryState>(
            serde_json::to_value(&generation.window_recovery).unwrap()
        )
        .unwrap(),
        generation.window_recovery
    );
    generation
        .window_recovery
        .windows
        .push(generation.window_recovery.windows[0].clone());
    assert!(validate_window_recovery(&generation).is_err());
    for event in [
        DesktopEvent::WindowProbe {
            window,
            client_connection: 40,
            token: 1,
            outcome: WindowProbeOutcome::Responded,
        },
        DesktopEvent::WindowForceQuit {
            window,
            client_connection: 40,
            outcome: WindowForceQuitOutcome::Unavailable {
                reason: WindowRecoveryUnavailable::ProcessUnavailable,
            },
        },
    ] {
        assert_eq!(
            serde_json::from_value::<DesktopEvent>(serde_json::to_value(&event).unwrap()).unwrap(),
            event
        );
    }
}
