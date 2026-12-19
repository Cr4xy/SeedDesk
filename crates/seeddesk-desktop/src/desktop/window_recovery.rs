//! Close-triggered recovery policy. A missed protocol reply is shown as a
//! missed reply; frame cadence and redraw delays are never evidence here.
use super::*;
use seeddesk_core::desktop_protocol::{
    WindowForceQuitOutcome, WindowProbeOutcome, WindowRecoveryUnavailable, MAX_DESKTOP_ACTIONS,
};

pub(super) const WINDOW_PROBE_WAIT_MICROS: u64 = 5 * MICROS_PER_SECOND;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct WindowRecoveryState {
    next_token: u64,
    pub(super) windows: Vec<WindowRecovery>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct WindowRecovery {
    pub(super) window: u64,
    pub(super) client_connection: u64,
    pub(super) token: u64,
    pub(super) force_quit_available: bool,
    pub(super) phase: WindowRecoveryPhase,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum WindowRecoveryPhase {
    Checking { deadline_micros: u64 },
    NoReply,
    Responded,
    Unavailable { reason: WindowRecoveryUnavailable },
    Ending,
    Refused { reason: WindowRecoveryUnavailable },
}

fn recovery_now() -> u64 {
    seeddesk_core::clock::behaviour_monotonic()
        .as_micros()
        .min(u128::from(u64::MAX)) as u64
}

fn live_target(state: &DesktopState, window: u64, connection: u64) -> bool {
    connection != 0
        && state
            .windows
            .iter()
            .any(|w| w.id == window && w.mapped && w.client_connection == connection)
}

impl WindowRecoveryState {
    fn begin(&mut self, window: u64, connection: u64, now: u64) -> Option<u64> {
        if let Some(pending) = self
            .windows
            .iter()
            .find(|r| r.window == window && r.client_connection == connection)
        {
            if matches!(
                pending.phase,
                WindowRecoveryPhase::Checking { .. }
                    | WindowRecoveryPhase::NoReply
                    | WindowRecoveryPhase::Ending
            ) {
                return None;
            }
        }
        self.next_token = self.next_token.checked_add(1)?;
        let token = self.next_token;
        self.windows.retain(|r| r.window != window);
        self.windows.push(WindowRecovery {
            window,
            client_connection: connection,
            token,
            force_quit_available: false,
            phase: WindowRecoveryPhase::Checking {
                deadline_micros: now.saturating_add(WINDOW_PROBE_WAIT_MICROS),
            },
        });
        Some(token)
    }

    fn settle(&mut self, windows: &BTreeSet<(u64, u64)>, now: u64) {
        self.windows
            .retain(|r| windows.contains(&(r.window, r.client_connection)));
        for recovery in &mut self.windows {
            if matches!(recovery.phase, WindowRecoveryPhase::Checking { deadline_micros } if now >= deadline_micros)
            {
                recovery.phase = WindowRecoveryPhase::NoReply;
            }
        }
    }
}

/// Apply after close admission (save prompts and chip-close policy), so only
/// a Close the broker actually receives starts a probe. Every ingress uses it.
pub(super) fn track_window_closes(
    state: &mut DesktopState,
    action: DesktopAction,
) -> DesktopAction {
    track_window_closes_at(state, action, recovery_now())
}

fn track_window_closes_at(
    state: &mut DesktopState,
    action: DesktopAction,
    now: u64,
) -> DesktopAction {
    fn count(action: &DesktopAction) -> usize {
        match action {
            DesktopAction::None => 0,
            DesktopAction::Batch { actions } => actions.iter().map(count).sum(),
            _ => 1,
        }
    }
    let mut slots = MAX_DESKTOP_ACTIONS.saturating_sub(count(&action));
    track_closes_with_slots(state, action, now, &mut slots)
}

fn live_targets(state: &DesktopState) -> BTreeSet<(u64, u64)> {
    state
        .windows
        .iter()
        .filter(|w| w.mapped)
        .map(|w| (w.id, w.client_connection))
        .collect()
}

fn track_closes_with_slots(
    state: &mut DesktopState,
    action: DesktopAction,
    now: u64,
    slots: &mut usize,
) -> DesktopAction {
    match action {
        DesktopAction::Batch { actions } => desktop_actions(
            actions
                .into_iter()
                .map(|a| track_closes_with_slots(state, a, now, slots)),
        ),
        DesktopAction::RequestWindow {
            window,
            request: WindowRequest::Close,
        } => {
            let connection = state
                .windows
                .iter()
                .find(|w| w.id == window && w.mapped)
                .map_or(0, |w| w.client_connection);
            let close = DesktopAction::RequestWindow {
                window,
                request: WindowRequest::Close,
            };
            if connection == 0 || *slots == 0 {
                return close;
            }
            let live = live_targets(state);
            let mut token = None;
            update_generation_state(state, |g| {
                g.window_recovery.settle(&live, now);
                token = g.window_recovery.begin(window, connection, now);
            });
            match token {
                Some(token) => {
                    *slots -= 1;
                    desktop_actions([
                        close,
                        DesktopAction::RequestWindow {
                            window,
                            request: WindowRequest::Probe { token },
                        },
                    ])
                }
                None => close,
            }
        }
        action => action,
    }
}

pub(super) fn note_window_probe(
    state: &mut DesktopState,
    window: u64,
    connection: u64,
    token: u64,
    outcome: WindowProbeOutcome,
) {
    if !live_target(state, window, connection) {
        return;
    }
    update_generation_state(state, |g| {
        let Some(r) =
            g.window_recovery.windows.iter_mut().find(|r| {
                r.window == window && r.client_connection == connection && r.token == token
            })
        else {
            return;
        };
        if !matches!(
            r.phase,
            WindowRecoveryPhase::Checking { .. } | WindowRecoveryPhase::NoReply
        ) {
            return;
        }
        match outcome {
            WindowProbeOutcome::Sent {
                force_quit_available,
            } => r.force_quit_available = force_quit_available,
            WindowProbeOutcome::Responded => {
                r.phase = WindowRecoveryPhase::Responded;
                r.force_quit_available = false;
            }
            WindowProbeOutcome::Unavailable { reason } => {
                r.phase = WindowRecoveryPhase::Unavailable { reason };
                r.force_quit_available = false;
            }
        }
    });
}

pub(super) fn note_window_force_quit(
    state: &mut DesktopState,
    window: u64,
    connection: u64,
    outcome: WindowForceQuitOutcome,
) {
    if !live_target(state, window, connection) {
        return;
    }
    update_generation_state(state, |g| {
        let Some(r) = g.window_recovery.windows.iter_mut().find(|r| {
            r.window == window
                && r.client_connection == connection
                && r.phase == WindowRecoveryPhase::Ending
        }) else {
            return;
        };
        if let WindowForceQuitOutcome::Unavailable { reason } = outcome {
            r.phase = WindowRecoveryPhase::Refused { reason };
            r.force_quit_available = false;
        }
    });
}

/// Ready for the recovery UI. Wait observes the original ping for another
/// interval; it never relabels an older reply as a newer probe's reply.
#[allow(dead_code)]
pub(super) fn wait_for_window(
    state: &mut DesktopState,
    window: u64,
    connection: u64,
) -> DesktopAction {
    wait_for_window_at(state, window, connection, recovery_now())
}

fn wait_for_window_at(
    state: &mut DesktopState,
    window: u64,
    connection: u64,
    now: u64,
) -> DesktopAction {
    if generation_state(state).locked() || !live_target(state, window, connection) {
        return DesktopAction::None;
    }
    let mut token = None;
    update_generation_state(state, |g| {
        let Some(r) = g.window_recovery.windows.iter_mut().find(|r| {
            r.window == window
                && r.client_connection == connection
                && matches!(r.phase, WindowRecoveryPhase::NoReply)
        }) else {
            return;
        };
        r.phase = WindowRecoveryPhase::Checking {
            deadline_micros: now.saturating_add(WINDOW_PROBE_WAIT_MICROS),
        };
        token = Some(r.token);
    });
    token.map_or(DesktopAction::None, |token| DesktopAction::RequestWindow {
        window,
        request: WindowRequest::Probe { token },
    })
}

/// Recovery UI may offer Retry for unavailable/refused checks. The new Close
/// remains an ask, and a fresh token cannot consume an older ping's pong.
#[allow(dead_code)]
pub(super) fn retry_window_recovery(
    state: &mut DesktopState,
    window: u64,
    connection: u64,
) -> DesktopAction {
    if generation_state(state).locked() || !live_target(state, window, connection) {
        return DesktopAction::None;
    }
    track_window_closes(
        state,
        DesktopAction::RequestWindow {
            window,
            request: WindowRequest::Close,
        },
    )
}

/// A deliberate press with the retained window and connection is required.
/// Only the missed-reply state can request termination; the broker rechecks
/// the native peer's original process and birth immediately before signalling.
#[allow(dead_code)]
pub(super) fn force_quit_unresponsive_window(
    state: &mut DesktopState,
    window: u64,
    connection: u64,
) -> DesktopAction {
    if generation_state(state).locked() || !live_target(state, window, connection) {
        return DesktopAction::None;
    }
    let mut admitted = false;
    update_generation_state(state, |g| {
        let Some(r) = g.window_recovery.windows.iter_mut().find(|r| {
            r.window == window
                && r.client_connection == connection
                && r.force_quit_available
                && r.phase == WindowRecoveryPhase::NoReply
        }) else {
            return;
        };
        r.phase = WindowRecoveryPhase::Ending;
        admitted = true;
    });
    if admitted {
        DesktopAction::RequestWindow {
            window,
            request: WindowRequest::ForceQuit {
                client_connection: connection,
            },
        }
    } else {
        DesktopAction::None
    }
}

pub(super) fn settle_window_recovery(state: &mut DesktopState) {
    let now = recovery_now();
    let current = generation_state(state);
    if current.window_recovery.windows.is_empty() {
        return;
    }
    // Most events change neither the target nor its deadline. In particular,
    // a retained Responded/NoReply result needs no clone of the whole desktop
    // state on every pointer motion or frame.
    let changed = current.window_recovery.windows.iter().any(|r| {
        !live_target(state, r.window, r.client_connection)
            || matches!(r.phase, WindowRecoveryPhase::Checking { deadline_micros } if now >= deadline_micros)
    });
    if changed {
        let live = live_targets(state);
        update_generation_state(state, |g| g.window_recovery.settle(&live, now));
    }
    if let Some(deadline) = generation_state(state)
        .window_recovery
        .windows
        .iter()
        .filter_map(|r| match r.phase {
            WindowRecoveryPhase::Checking { deadline_micros } => Some(deadline_micros),
            _ => None,
        })
        .min()
    {
        request_wake(
            state,
            deadline
                .saturating_sub(now)
                .clamp(MIN_DESKTOP_WAKE_MICROS, MAX_DESKTOP_WAKE_MICROS),
        );
    }
}

pub(super) fn validate_window_recovery(generation: &GenerationState) -> Result<()> {
    let recovery = &generation.window_recovery;
    let mut windows = BTreeSet::new();
    let mut tokens = BTreeSet::new();
    if recovery.windows.iter().any(|r| {
        r.window == 0
            || r.client_connection == 0
            || r.token == 0
            || r.token > recovery.next_token
            || !windows.insert(r.window)
            || !tokens.insert(r.token)
    }) {
        bail!("window recovery state has invalid identities");
    }
    Ok(())
}

#[cfg(test)]
#[path = "window_recovery_tests.rs"]
mod tests;
