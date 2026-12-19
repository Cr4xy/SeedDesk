//! Passive button readings for Settings, including buttons kept by desktop gestures.
use super::*;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct MouseButtons {
    held: [Option<u64>; 3],
    subscriptions: BTreeMap<u64, ButtonSubscription>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct ButtonSubscription {
    owner: DesktopApplicationInstance,
    sent: [bool; 3],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Subscribe {
    service: String,
    version: u32,
}

fn message(buttons: [bool; 3]) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({"version": 1, "buttons": buttons}))
        .expect("three button states serialize")
}

fn button_index(button: u32) -> Option<usize> {
    match button {
        0x110 => Some(0),
        0x112 => Some(1),
        0x111 => Some(2),
        _ => None,
    }
}

fn button_window_live(state: &DesktopState, id: u64) -> bool {
    state.focused_window == Some(id)
        && !state.power.lock_required
        && !generation_state(state).locked()
        && InteractionRoute::of(state).pointer() == InteractionOwner::Shell
        && state
            .windows
            .iter()
            .any(|window| window.id == id && window.mapped && window.presentation.shown)
}

impl MouseButtons {
    fn reading(&self, state: &DesktopState, owner: DesktopApplicationInstance) -> [bool; 3] {
        self.held.map(|held| {
            held.is_some_and(|id| {
                button_window_live(state, id)
                    && state
                        .windows
                        .iter()
                        .any(|window| window.id == id && window.application_instance == Some(owner))
            })
        })
    }
}

pub(super) fn subscribe_mouse_buttons(
    state: &mut DesktopState,
    request: u64,
    owner: DesktopApplicationInstance,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    if descriptor
        || request == 0
        || !serde_json::from_slice::<Subscribe>(body)
            .is_ok_and(|call| call.service == "pointer_buttons" && call.version == 1)
    {
        return DesktopAction::AnswerDesktopServiceRequest {
            request,
            body: br#"{"error":"The button observation request was refused."}"#.to_vec(),
        };
    }
    let sent = generation_state(state).mouse_buttons.reading(state, owner);
    update_generation_state(state, |generation| {
        generation
            .mouse_buttons
            .subscriptions
            .insert(request, ButtonSubscription { owner, sent });
    });
    DesktopAction::EstablishDesktopServiceSubscription {
        request,
        body: message(sent),
    }
}

/// Observe local transitions before autoscroll or another desktop gesture consumes them.
pub(super) fn note_mouse_buttons(state: &mut DesktopState, event: &DesktopEvent) {
    let DesktopEvent::PointerButton {
        button,
        state: pressed,
        target_window,
        ..
    } = event
    else {
        return;
    };
    let Some(index) = button_index(*button) else {
        return;
    };
    let held = (*pressed == DesktopPointerButtonState::Pressed)
        .then_some(*target_window)
        .flatten();
    if generation_state(state).mouse_buttons.held[index] != held {
        update_generation_state(state, |generation| {
            generation.mouse_buttons.held[index] = held
        });
    }
}

/// Losing focus or entering a desktop modal ends the observation, even without a release.
pub(super) fn publish_mouse_buttons(state: &mut DesktopState) -> DesktopAction {
    let monitor = &generation_state(state).mouse_buttons;
    let held = monitor
        .held
        .map(|window| window.filter(|id| button_window_live(state, *id)));
    let updates = monitor
        .subscriptions
        .iter()
        .filter_map(|(request, subscription)| {
            let next = monitor.reading(state, subscription.owner);
            (next != subscription.sent).then_some((*request, next))
        })
        .collect::<Vec<_>>();
    if held == monitor.held && updates.is_empty() {
        return DesktopAction::None;
    }
    update_generation_state(state, |generation| {
        generation.mouse_buttons.held = held;
        for (request, next) in &updates {
            generation
                .mouse_buttons
                .subscriptions
                .get_mut(request)
                .expect("existing subscriber")
                .sent = *next;
        }
    });
    desktop_actions(updates.into_iter().map(|(request, buttons)| {
        DesktopAction::SendDesktopServiceEvent {
            request,
            body: message(buttons),
        }
    }))
}

pub(super) fn restore_mouse_buttons(state: &mut DesktopState, request: u64) -> DesktopAction {
    let Some(subscription) = generation_state(state)
        .mouse_buttons
        .subscriptions
        .get(&request)
        .cloned()
    else {
        return DesktopAction::None;
    };
    let buttons = generation_state(state)
        .mouse_buttons
        .reading(state, subscription.owner);
    update_generation_state(state, |generation| {
        generation
            .mouse_buttons
            .subscriptions
            .get_mut(&request)
            .expect("existing subscriber")
            .sent = buttons;
    });
    DesktopAction::EstablishDesktopServiceSubscription {
        request,
        body: message(buttons),
    }
}

pub(super) fn close_mouse_buttons(state: &mut DesktopState, request: u64) {
    if generation_state(state)
        .mouse_buttons
        .subscriptions
        .contains_key(&request)
    {
        update_generation_state(state, |generation| {
            generation.mouse_buttons.subscriptions.remove(&request);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const OWNER: DesktopApplicationInstance = DesktopApplicationInstance::Launch { serial: 701 };
    const REQUEST: &[u8] = br#"{"service":"pointer_buttons","version":1}"#;

    fn desktop() -> DesktopState {
        let mut state = super::super::tests::desk_state();
        state.windows[0].application_id = Some(SETTINGS_APPLICATION_ID.into());
        state.windows[0].application_instance = Some(OWNER);
        state.focused_window = Some(state.windows[0].id);
        state.pointer = Point { x: 100.0, y: 150.0 };
        state
    }

    fn event(state: DesktopState, event: DesktopEvent) -> (DesktopState, DesktopAction) {
        let response = handle_request(
            BrokerRequest::Event { state, event },
            &DesktopPolicy::default(),
        );
        let DesktopResponse::Updated { state, action, .. } = response else {
            panic!("event refused");
        };
        (state, action)
    }

    fn button(state: DesktopState, pressed: bool) -> (DesktopState, DesktopAction) {
        let position = state.pointer;
        let target_window = Some(state.windows[0].id);
        event(
            state,
            DesktopEvent::PointerButton {
                origin: PointerButtonOrigin::Native,
                source_time: InputTime {
                    epoch: 1,
                    micros: if pressed { 1_000 } else { 2_000 },
                },
                press_sequence: 1,
                position,
                button: 0x112,
                state: if pressed {
                    DesktopPointerButtonState::Pressed
                } else {
                    DesktopPointerButtonState::Released
                },
                target_window,
            },
        )
    }

    fn sent(action: &DesktopAction, request: u64) -> Option<[bool; 3]> {
        match action {
            DesktopAction::SendDesktopServiceEvent { request: id, body } if *id == request => {
                serde_json::from_value(
                    serde_json::from_slice::<serde_json::Value>(body).unwrap()["buttons"].clone(),
                )
                .ok()
            }
            DesktopAction::Batch { actions } => {
                actions.iter().find_map(|action| sent(action, request))
            }
            _ => None,
        }
    }

    #[test]
    fn held_middle_is_observed_while_autoscroll_keeps_the_click() {
        let mut state = desktop();
        assert!(matches!(
            subscribe_mouse_buttons(&mut state, 71, OWNER, REQUEST, false),
            DesktopAction::EstablishDesktopServiceSubscription { .. }
        ));
        let other = DesktopApplicationInstance::Launch { serial: 702 };
        subscribe_mouse_buttons(&mut state, 72, other, REQUEST, false);
        let (state, action) = button(state, true);
        assert_eq!(sent(&action, 71), Some([false, true, false]));
        assert_eq!(sent(&action, 72), None);
        assert!(
            state.pointer_hold.is_some(),
            "automatic scrolling still owns the gesture"
        );
        let (state, action) = button(state, false);
        assert_eq!(sent(&action, 71), Some([false; 3]));
        assert!(state.pointer_hold.is_none());
    }

    #[test]
    fn button_observation_clears_on_focus_loss_and_restores_only_live_subscriptions() {
        let mut state = desktop();
        subscribe_mouse_buttons(&mut state, 71, OWNER, REQUEST, false);
        let (mut state, _) = button(state, true);
        state.focused_window = None;
        assert_eq!(
            sent(&publish_mouse_buttons(&mut state), 71),
            Some([false; 3])
        );
        state.focused_window = Some(state.windows[0].id);
        assert!(matches!(
            publish_mouse_buttons(&mut state),
            DesktopAction::None
        ));
        let encoded = serde_json::to_vec(&generation_state(&state).mouse_buttons).unwrap();
        let restored: MouseButtons = serde_json::from_slice(&encoded).unwrap();
        update_generation_state(&mut state, |generation| generation.mouse_buttons = restored);
        assert!(matches!(
            restore_mouse_buttons(&mut state, 71),
            DesktopAction::EstablishDesktopServiceSubscription { .. }
        ));
        close_mouse_buttons(&mut state, 71);
        assert!(matches!(
            restore_mouse_buttons(&mut state, 71),
            DesktopAction::None
        ));
        assert!(matches!(
            subscribe_mouse_buttons(&mut state, 73, OWNER, REQUEST, true),
            DesktopAction::AnswerDesktopServiceRequest { .. }
        ));
    }
}
