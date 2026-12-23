use super::runtime_events::{ResponseActivationContext, ResponseActivationEvidence};
use super::*;
use crate::desktop_observation::ObservedInputGeneration;
use crate::desktop_protocol::TouchpadSwipeStage;
use smithay::wayland::input_method::InputMethodSeat;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum KeyboardAction {
    ArmReload,
    DisableEffect,
    SwitchVt(i32),
    RevokeKeyboardLease,
}

/// How many windows a rejection describes before it stops naming them. A
/// desktop this large is already past what one journal line should carry, and
/// the count that follows says how much was left out.
pub(super) const MAX_DESCRIBED_WINDOWS: usize = 24;

/// Describes the desktop shape (outputs, windows, geometry, app IDs) so a rejected round trip is
/// reproducible without the desktop up; never includes window titles, command lines, or paths.
pub(super) fn describe_desktop_shape(state: &DesktopState) -> String {
    let outputs = state
        .outputs
        .iter()
        .zip(
            state
                .displays
                .iter()
                .map(Some)
                .chain(std::iter::repeat(None)),
        )
        .map(|(output, display)| {
            format!(
                "{}x{}+{}+{}@{}%",
                output.width,
                output.height,
                output.x,
                output.y,
                display.map_or(0, |display| display.scale_percent)
            )
        })
        .collect::<Vec<_>>();
    let windows = state
        .windows
        .iter()
        .take(MAX_DESCRIBED_WINDOWS)
        .map(|window| {
            format!(
                "{}:{}x{}+{}+{}{}{}{}{} {}",
                window.id,
                window.rectangle.width,
                window.rectangle.height,
                window.rectangle.x,
                window.rectangle.y,
                if window.mapped { " mapped" } else { "" },
                if window.presentation.shown {
                    ""
                } else {
                    " withheld"
                },
                if window.presentation.maximized {
                    " maximized"
                } else {
                    ""
                },
                if window.presentation.fullscreen {
                    " fullscreen"
                } else {
                    ""
                },
                window.application_id.as_deref().unwrap_or("unmanaged")
            )
        })
        .collect::<Vec<_>>();
    let elided = state.windows.len().saturating_sub(windows.len());
    // A role is a bounded identifier the protocol refuses to let carry
    // anything else, so naming it here keeps the rule that a journal line
    // holds identities and geometry and nothing a person wrote or opened.
    let inlays = state
        .inlays
        .iter()
        .take(MAX_DESCRIBED_WINDOWS)
        .map(|inlay| {
            format!(
                "{}:{}{}",
                inlay.id,
                inlay.role,
                inlay.placement.map_or_else(
                    || " unplaced".to_owned(),
                    |placement| format!(
                        " {}x{}+{}+{}",
                        placement.width, placement.height, placement.x, placement.y
                    ),
                )
            )
        })
        .collect::<Vec<_>>();
    let elided_inlays = state.inlays.len().saturating_sub(inlays.len());
    format!(
        "outputs [{}] windows [{}{}] inlays [{}{}] focused {:?} pointer ({:.1}, {:.1}) scene {} \
         elements",
        outputs.join(", "),
        windows.join(", "),
        if elided == 0 {
            String::new()
        } else {
            format!(", and {elided} more")
        },
        inlays.join(", "),
        if elided_inlays == 0 {
            String::new()
        } else {
            format!(", and {elided_inlays} more")
        },
        state.focused_window,
        state.pointer.x,
        state.pointer.y,
        state.scene.len()
    )
}

pub(super) struct PendingKeyOutcome {
    /// Desktop state after the key only when the generation changed it; unchanged answers stay None
    /// so typing never reconfigures windows or moves the pointer.
    pub(super) state: Option<DesktopState>,
    /// Timer wake-up is held only by the broker (not in snapshots), so it is preserved even when
    /// `state` is None. Dropping it leaves a stale deadline that gives the next keypress a full
    /// repeat delay at once, causing spurious character repeats.
    pub(super) wake_after_micros: Option<u64>,
    action: DesktopAction,
    preferences: PreparedPreferenceWrite,
    executables: PreparedExecutableResponse,
}

impl PendingKeyOutcome {
    pub(super) fn of(
        before: &DesktopState,
        mut answered: DesktopState,
        action: DesktopAction,
    ) -> Result<Self> {
        let preferences = PreparedPreferenceWrite::prepare(&action, &answered.persistent_state)?;
        let executables =
            PreparedExecutableResponse::prepare(&action, &before.prepared_executables)?;
        // Compare without wake_after_micros: broker-held state omits it, so leaving it in marks
        // every frame changed.
        let wake_after_micros = answered.wake_after_micros.take();
        let changed = answered != *before;
        answered.wake_after_micros = wake_after_micros;
        Ok(Self {
            state: changed.then_some(answered),
            wake_after_micros,
            action,
            preferences,
            executables,
        })
    }
}

enum KeyDisposition {
    /// No key code the generation could be told about: straight to the
    /// client, as the keymap delivered it.
    Forward,
    /// Kept from the client whatever the generation says — the release of a
    /// key it kept, or a permanent key — with the generation only told, and
    /// the permanent action still to carry out.
    Kept {
        key: Option<KeyPress>,
        action: Option<KeyboardAction>,
    },
    Decide {
        key: KeyPress,
        modifiers: ModifiersState,
    },
}

pub(super) struct KeyDecision {
    pub(super) source: crate::desktop_protocol::KeyInputSource,
    delivery: Option<wayland_keyboard_delivery::DeliveryRoute>,
    pub(super) remote: Option<u64>,
    keycode: Keycode,
    press_serial: u64,
    /// The press's number among physical presses, zero when it has none.
    pub(super) press_sequence: u64,
    state: KeyState,
    time: u32,
    mods_changed: bool,
    modifiers_before: ModifiersState,
    modifiers: ModifiersState,
    control_paused: bool,
    modifier_key: bool,
    epoch: u64,
    /// Whether the answer decides if the client hears the key; otherwise it
    /// was already kept, and the generation was only told.
    decides: bool,
}

impl KeyDecision {
    pub(super) fn virtual_key(
        input: crate::desktop_protocol::VirtualKeyInput,
        modifiers_before: ModifiersState,
        modifiers: ModifiersState,
        mods_changed: bool,
        modifier_key: bool,
        epoch: u64,
    ) -> Self {
        Self {
            delivery: None,
            source: crate::desktop_protocol::KeyInputSource::Virtual {
                source: input.source,
                origin: input.origin,
                target: input.target,
            },
            remote: match input.origin {
                crate::desktop_protocol::VirtualKeyOrigin::Local => None,
                crate::desktop_protocol::VirtualKeyOrigin::Remote { input } => Some(input),
            },
            keycode: Keycode::new(input.code + 8),
            press_serial: 0,
            press_sequence: 0,
            state: if input.state == ShortcutKeyState::Pressed {
                KeyState::Pressed
            } else {
                KeyState::Released
            },
            time: 0,
            mods_changed,
            modifiers_before,
            modifiers,
            control_paused: false,
            modifier_key,
            epoch,
            decides: true,
        }
    }
}

#[cfg(test)]
impl KeyDecision {
    /// Lets a deterministic native probe supply a policy answer after the
    /// accepted source/XKB transition, including consumption of an owned Up.
    pub(super) fn headless_release(
        keycode: Keycode,
        modifiers_before: ModifiersState,
        modifiers: ModifiersState,
        mods_changed: bool,
        epoch: u64,
    ) -> Self {
        Self {
            delivery: None,
            source: crate::desktop_protocol::KeyInputSource::Physical,
            remote: None,
            keycode,
            press_serial: 0,
            press_sequence: 0,
            state: KeyState::Released,
            time: 0,
            mods_changed,
            modifiers_before,
            modifiers,
            control_paused: false,
            modifier_key: false,
            epoch,
            decides: true,
        }
    }
}

pub(super) fn extend_keyboard_timestamp(previous: u64, time: u32) -> u64 {
    // Zero also labels synthetic device-removal releases. Libinput's wire
    // clock wraps after roughly 49 days; retain a monotonic extended reading.
    if time == 0 {
        return previous;
    }
    if previous == 0 {
        return u64::from(time);
    }
    let elapsed = time.wrapping_sub(previous as u32);
    if elapsed < u32::MAX / 2 {
        previous.saturating_add(u64::from(elapsed))
    } else {
        previous
    }
}

/// Only the first device press and final device release change the seat.
/// Repetition and overlapping keyboards cannot create duplicate transitions.
pub(super) fn record_keyboard_transition(
    pressed: &mut HashMap<String, HashSet<Keycode>>,
    device: &str,
    key: Keycode,
    state: KeyState,
) -> bool {
    let was_held = pressed.values().any(|keys| keys.contains(&key));
    match state {
        KeyState::Pressed => {
            pressed.entry(device.to_owned()).or_default().insert(key);
            !was_held
        }
        KeyState::Released => {
            let removed = pressed
                .get_mut(device)
                .is_some_and(|keys| keys.remove(&key));
            removed && !pressed.values().any(|keys| keys.contains(&key))
        }
    }
}

pub(super) fn broker_keyboard_action(
    modifiers: &ModifiersState,
    xkb_code: u32,
    state: KeyState,
) -> Option<KeyboardAction> {
    if state != KeyState::Pressed {
        return None;
    }
    let m = ShortcutModifiers {
        ctrl: modifiers.ctrl,
        alt: modifiers.alt,
        shift: modifiers.shift,
        logo: modifiers.logo,
    };
    match crate::desktop_protocol::PermanentShortcut::matching(m, xkb_code.checked_sub(8)?)? {
        crate::desktop_protocol::PermanentShortcut::Reload => Some(KeyboardAction::ArmReload),
        crate::desktop_protocol::PermanentShortcut::DisableEffect => {
            Some(KeyboardAction::DisableEffect)
        }
        crate::desktop_protocol::PermanentShortcut::SwitchVt(vt) => {
            Some(KeyboardAction::SwitchVt(i32::from(vt)))
        }
    }
}

/// True for physical press/down/tip events that must revoke remote-control streams before local
/// routing; motion and hover never revoke.
fn revokes_input_streams(message: &InputMessage) -> bool {
    match message {
        InputMessage::TouchSource { input, .. } => revokes_input_streams(input),
        InputMessage::Key {
            state: KeyState::Pressed,
            ..
        }
        | InputMessage::PointerButton {
            state: ButtonState::Pressed,
            ..
        }
        | InputMessage::TouchDown { .. } => true,
        InputMessage::TabletTool { input, .. } => matches!(
            input.change,
            crate::desktop_protocol::DesktopTabletChange::Tip { down: true }
                | crate::desktop_protocol::DesktopTabletChange::Button {
                    state: DesktopPointerButtonState::Pressed,
                    ..
                }
        ),
        _ => false,
    }
}

impl Runtime {
    fn poll_desktop_preferences(&mut self) {
        if self.desktop_restored {
            if let Some(notice) = self
                .desktop_store
                .take_load_notice(&self.wayland.desktop_persistent_state)
            {
                self.dispatch_saved_preferences(notice);
            }
        }
        if let Some(load) = self
            .desktop_store
            .completed_read()
            .filter(|_| matches!(self.desktop_store.load, DesktopStoreLoad::Unreadable(_)))
        {
            match load {
                DesktopStoreLoad::Unreadable(reason) => {
                    self.desktop_store.load = DesktopStoreLoad::Unreadable(reason.clone());
                    self.dispatch_desktop_event(DesktopEvent::PersistentStateRead {
                        state: None,
                        error: Some(reason),
                    });
                }
                load => {
                    let state = self.desktop_store.stage_recovery(load);
                    self.dispatch_desktop_event(DesktopEvent::PersistentStateRead {
                        state,
                        error: None,
                    });
                }
            }
        }
        for result in self.desktop_store.saved() {
            self.dispatch_saved_preferences(result);
        }
    }

    /// Drain one message at a time rather than upfront so releases queued mid-turn arrive before
    /// repeat timers wake.
    pub(super) fn apply_input(&mut self) {
        self.poll_desktop_preferences();
        self.input.serve(&mut self.session);
        let Some(first) = self.next_input_message() else {
            // A snapshot result is delivered by another event source. Waiting
            // until this post-dispatch input drain has run prevents a key the
            // input thread already observed from racing the reload commit.
            self.maybe_reload_desktop();
            return;
        };
        let _span = performance::span(Phase::InputDeliver);
        // Collects every pointer position seen in this drain so every output the cursor left
        // damages its old location; positions arriving after the queue empties belong to the next
        // turn.
        let mut visited = Vec::new();
        let mut world_clicked = false;
        let mut pending_motion = PendingPointerInput::default();
        let mut first = Some(first);
        while let Some(message) = first.take().or_else(|| self.next_input_message()) {
            let (messages, receipt, observed_kind) = match message {
                InputMessage::Observed { event, messages } => {
                    let observed_kind = Some(event.kind);
                    let valid = !messages.is_empty()
                        && messages
                            .iter()
                            .all(|message| !matches!(message, InputMessage::Observed { .. }));
                    let receipt = valid
                        .then(|| self.input_consumption.receive(event))
                        .flatten();
                    (messages, receipt, observed_kind)
                }
                message => (vec![message], None, None),
            };
            self.input_generation = ObservedInputGeneration::NotRequired;
            // Generation-queued work from this input settles `receipt` once answered, except routed
            // motion, which settles through the coalesced motion batch instead.
            self.open_input_admission(receipt, observed_kind);
            let mut motion = false;
            for message in messages {
                if revokes_input_streams(&message) {
                    self.stop_all_input_streams();
                }
                if self.power_input(&message) {
                    continue;
                }
                motion |= matches!(message, InputMessage::PointerMoved { .. });
                if matches!(
                    message,
                    InputMessage::PointerMoved { .. } | InputMessage::PointerButton { .. }
                ) {
                    self.cancel_tablet_navigation();
                    self.wayland.activate_tablet_cursor(None);
                }
                match message {
                    InputMessage::Observed { .. } => {
                        // Only the physical owner can wrap input. A nested envelope
                        // is unavailable evidence and has no routing meaning.
                        continue;
                    }
                    InputMessage::PointerMoved {
                        moved,
                        relative,
                        time,
                    } => {
                        if receipt.is_some()
                            && observed_kind
                                == Some(
                                    crate::desktop_observation::ObservedInputKind::PointerMotion,
                                )
                        {
                            self.wayland.note_assisted_local_motion();
                        }
                        if let Some(serial) = receipt {
                            self.input_consumption.queue_motion(serial);
                        }
                        if let Some(moved) = moved {
                            if visited.is_empty() {
                                visited.push(moved.previous);
                            }
                            visited.push(moved.current);
                            pending_motion.position = Some((moved.current, time));
                        }
                        if let Some(relative) = relative {
                            RelativePointerMotion::accumulate(
                                &mut pending_motion.relative,
                                relative,
                            );
                        }
                    }
                    InputMessage::PointerButton {
                        origin,
                        position,
                        button,
                        state,
                        time,
                        source_time,
                        press_sequence,
                    } => {
                        if state == ButtonState::Pressed {
                            self.wayland.invalidate_assisted_pointer_context();
                        }
                        self.apply_pointer_motion(&mut pending_motion);
                        if state == ButtonState::Pressed {
                            self.touch_cursor_fun();
                            self.kick_cursor_swing(|physics| f64::from(physics.press_spin));
                        }
                        // Device retirement closes the same native hold, but
                        // retains its distinct provenance in the desktop event.
                        let native =
                            matches!(origin,
                            crate::desktop_protocol::PointerButtonOrigin::Native
                            | crate::desktop_protocol::PointerButtonOrigin::NativeRetirement
                        );
                        // Buttons are already counted once on the observing input thread;
                        // incrementing again here would double-count clicks.
                        note_pointer_button(
                            &mut self.wayland.pressed_pointer_buttons,
                            button,
                            state,
                        );
                        // The serial the press this release ends was delivered
                        // with, read before the release forgets it.
                        let released_press_serial = (native && state == ButtonState::Released)
                            .then(|| self.wayland.held_pointer_presses.delivered_serial(button))
                            .flatten();
                        world_clicked |= self.note_world_pointer_button(
                            button,
                            state == ButtonState::Pressed,
                            position,
                        );
                        if native {
                            if state == ButtonState::Pressed {
                                self.wayland.held_pointer_presses.press(PointerPress {
                                    sequence: press_sequence,
                                    time: source_time,
                                    button,
                                    position,
                                });
                            } else {
                                self.wayland.held_pointer_presses.release(button);
                            }
                        }
                        // The place the seat's live press was made, which is what a
                        // surface has to be standing over to have arrived under the
                        // pointer rather than been travelled to.
                        if self.wayland.pressed_pointer_buttons.is_empty() {
                            self.wayland.pressed_pointer_origin = None;
                        } else if self.wayland.pressed_pointer_origin.is_none() {
                            self.wayland.pressed_pointer_origin = Some(position);
                        }
                        let over_local_popup =
                            self.wayland.local_input_popup_at(position).is_some();
                        let local_popup = modal_pointer_button_captured(
                            &mut self.wayland.input_method.popup_buttons,
                            over_local_popup,
                            button,
                            state,
                        );
                        let target_window = self
                            .wayland
                            .pointer_focused_window()
                            .or_else(|| self.wayland.retained_window_at(position));
                        // A lent pointer's press is the desktop's wherever it
                        // lands, exactly as one on a modal plane is.
                        let modal_claim =
                            !local_popup && self.wayland.desktop_claims_pointer_at(position);
                        // A controlled window holds no physical pointer focus, so
                        // the press that hands control back finds it by hit test.
                        let controlled_target =
                            self.wayland.window_overlay_at(position).or_else(|| {
                                (!modal_claim)
                                    .then(|| {
                                        target_window
                                            .or_else(|| self.wayland.controlled_window_at(position))
                                    })
                                    .flatten()
                            });
                        let control_paused = native
                            && state == ButtonState::Pressed
                            && controlled_target
                                .is_some_and(|window| self.wayland.pause_window_control_at(window));
                        // Buttons claimed by the desktop never reach clients and route their
                        // release like the press, even if the claim ends in between.
                        let desktop_claim =
                            !local_popup && self.wayland.desktop_claims_pointer_button(button);
                        // A desktop-owned window blocks client delivery only at
                        // its own presented geometry and stacking level, while
                        // preserving local IM popups and active client grabs.
                        let desktop_window_claim = !local_popup
                            && !self.wayland.pointer.is_grabbed()
                            && self.wayland.desktop_owned_window_at(position).is_some();
                        // A primary press on a client's press trigger is withheld (with its
                        // release) from grabs, focus/stacking, and generation so menus stay open;
                        // modal, paused, and desktop claims still take precedence.
                        let trigger = (state == ButtonState::Pressed
                            && button == PRESS_TRIGGER_BUTTON
                            && !modal_claim
                            && !control_paused
                            && !desktop_claim
                            && !desktop_window_claim)
                            .then(|| self.wayland.press_trigger_at(position))
                            .flatten();
                        let trigger_captured = modal_pointer_button_captured(
                            &mut self.wayland.triggered_pointer_buttons,
                            trigger.is_some(),
                            button,
                            state,
                        );
                        if let Some(trigger) = trigger {
                            trigger.triggered();
                        }
                        let modal_captured = modal_pointer_button_captured(
                            &mut self.wayland.modal_pointer_buttons,
                            modal_claim || control_paused || desktop_claim || desktop_window_claim,
                            button,
                            state,
                        ) || trigger_captured;
                        // Records a press withheld solely by desktop button claim so it can still
                        // be handed back as a click once its release is also kept; any other press
                        // ends that.
                        let kept_from = (!modal_claim
                            && !control_paused
                            && !desktop_window_claim
                            && self.wayland.desktop_keeps_pointer_button(button))
                        .then_some(target_window)
                        .flatten();
                        if native {
                            self.wayland.note_kept_pointer_button(
                                button,
                                state == ButtonState::Pressed,
                                kept_from,
                                modal_captured,
                            );
                        } else if state == ButtonState::Pressed {
                            // A synthesized action retires an old deferred native
                            // click, but can never create or release one itself.
                            self.wayland
                                .note_kept_pointer_button(button, true, None, false);
                        }
                        // Record button outcome here before a popup grab or release changes focus;
                        // these outcomes must account for every transition counted by the input
                        // thread.
                        if native {
                            performance::recorder().increment(pointer_button_outcome(
                                modal_captured,
                                self.wayland.pointer.current_focus().is_some(),
                            ));
                        }
                        // A press the desktop kept is the pointer's latest
                        // all the same, and no client received it.
                        if modal_captured && state == ButtonState::Pressed {
                            forget_seat_press(&self.wayland.seat, PressSource::Pointer);
                        }
                        if !modal_captured {
                            self.wayland.flush_pending_pointer_motion(true);
                            let pointer = self.wayland.pointer.clone();
                            let serial = SERIAL_COUNTER.next_serial();
                            if native && state == ButtonState::Pressed {
                                self.wayland.held_pointer_presses.delivered(button, serial);
                            }
                            let focused_surface = self.wayland.pointer.current_focus();
                            if native {
                                if let Some(surface) = &focused_surface {
                                    note_input_delivered(&surface.0, InputKind::Discrete);
                                }
                            }
                            // A release ends the gesture its press began, and it
                            // is recorded before the client that receives it can
                            // ask for an activation token with that press.
                            if native && state == ButtonState::Released {
                                if let Some(surface) = &focused_surface {
                                    let surface: WlSurface = surface.clone().into();
                                    let released_here = self
                                        .wayland
                                        .pointer_focus_at(position)
                                        .is_some_and(|(under, _)| under == surface);
                                    self.wayland.end_physical_user_intent(
                                        PhysicalGesture::PointerButton(button),
                                        released_press_serial.map(Into::into),
                                        &surface,
                                        released_here,
                                    );
                                }
                            }
                            // The client the press reaches records it as it
                            // arrives; a press that reaches none leaves the
                            // pointer with no press a menu may name.
                            if state == ButtonState::Pressed {
                                forget_seat_press(&self.wayland.seat, PressSource::Pointer);
                            }
                            if !self.tablet_pointer_holds(button) {
                                pointer.button(
                                    &mut self.wayland,
                                    &SeatButtonEvent {
                                        serial,
                                        time,
                                        button,
                                        state,
                                    },
                                );
                            }
                            pointer.frame(&mut self.wayland);
                            if state == ButtonState::Released {
                                self.wayland.replace_released_toplevel_drag_button(button);
                                // Must precede the release event below so releasing an earlier DnD
                                // button does not end the move while another holds.
                                self.forward_pending_window_move();
                            }
                            if native && state == ButtonState::Pressed {
                                if let Some(surface) = focused_surface {
                                    self.wayland.remember_physical_user_intent(
                                        serial,
                                        surface.into(),
                                        Some(PhysicalGesture::PointerButton(button)),
                                    );
                                }
                            }
                            // Re-resolve pointer focus when dismissing a popup grab leaves no
                            // focus, or when the last button releases over a newly opened
                            // surface/menu; otherwise the next click would miss until the pointer
                            // moves.
                            if self.wayland.pointer.current_focus().is_none()
                                || self.wayland.pressed_pointer_buttons.is_empty()
                            {
                                self.wayland.synchronize_pointer_focus(
                                    time,
                                    PointerRouteChange::DesktopMoved,
                                );
                            }
                        }
                        if !local_popup
                            && !control_paused
                            && !trigger_captured
                            && self.wayland.desktop.manifest.input_interest.pointer_buttons
                        {
                            let state = match state {
                                ButtonState::Pressed => DesktopPointerButtonState::Pressed,
                                ButtonState::Released => DesktopPointerButtonState::Released,
                            };
                            let event = DesktopEvent::PointerButton {
                                origin,
                                position,
                                button,
                                state,
                                source_time,
                                press_sequence,
                                target_window,
                            };
                            if observed_kind
                                == Some(
                                    crate::desktop_observation::ObservedInputKind::PointerButton,
                                )
                                && receipt.is_some()
                                && (modal_captured || target_window.is_none())
                            {
                                self.dispatch_local_shell_pointer_event(event, press_sequence);
                            } else {
                                self.dispatch_desktop_event(event);
                            }
                        }
                        if !self.wayland.pending_client_events.is_empty() {
                            self.forward_client_events();
                        }
                    }
                    InputMessage::PointerAxis { frame } => {
                        self.apply_pointer_motion(&mut pending_motion);
                        let vertical = frame
                            .v120
                            .map_or(frame.axis.1, |(_, vertical)| f64::from(vertical) / 120.0);
                        // A swinging pointer spins with the wheel: one turn's
                        // worth per notch, or per notch's distance of a
                        // touchpad's scroll.
                        let notches = frame.v120.map_or(frame.axis.1 / 15.0, |(_, vertical)| {
                            f64::from(vertical) / 120.0
                        });
                        self.touch_cursor_fun();
                        self.kick_cursor_swing(|physics| f64::from(physics.wheel_spin) * notches);
                        // Scroll often arrives with a resting pointer, so re-resolve focus here
                        // (coalesced if unchanged) to avoid routing to a surface/menu/tooltip that
                        // appeared or closed since the last motion.
                        self.wayland.synchronize_pointer_focus(
                            frame.time,
                            PointerRouteChange::DesktopMoved,
                        );
                        let modal_claim = self
                            .wayland
                            .desktop_claims_pointer_at(self.wayland.pointer_positions.input);
                        let controlled_target = self
                            .wayland
                            .window_overlay_at(self.wayland.pointer_positions.input)
                            .or_else(|| {
                                (!modal_claim)
                                    .then(|| {
                                        self.wayland.pointer_focused_window().or_else(|| {
                                            self.wayland.controlled_window_at(
                                                self.wayland.pointer_positions.input,
                                            )
                                        })
                                    })
                                    .flatten()
                            });
                        let control_paused = controlled_target
                            .is_some_and(|window| self.wayland.pause_window_control_at(window));
                        let desktop_window_claim = !self.wayland.pointer.is_grabbed()
                            && self
                                .wayland
                                .desktop_owned_window_at(self.wayland.pointer_positions.input)
                                .is_some();
                        // Record scroll outcome before dispatch: the seat silently drops scrolls
                        // with no focus, so afterwards it is indistinguishable from delivered.
                        performance::recorder().increment(pointer_scroll_outcome(
                            modal_claim || control_paused || desktop_window_claim,
                            self.wayland.pointer.current_focus().is_some(),
                        ));
                        if !modal_claim && !control_paused && !desktop_window_claim {
                            // Axis values are relative deltas. None may be
                            // replaced by a newer value: after the absolute
                            // catch-up, every scroll frame keeps its full total.
                            self.wayland.flush_pending_pointer_motion(true);
                            let pointer = self.wayland.pointer.clone();
                            if let Some(surface) = pointer.current_focus() {
                                note_input_delivered(&surface.0, InputKind::Discrete);
                            }
                            pointer.axis(&mut self.wayland, frame);
                            pointer.frame(&mut self.wayland);
                        }
                        if self
                            .wayland
                            .local_input_popup_at(self.wayland.pointer_positions.input)
                            .is_none()
                            && !control_paused
                            && self.wayland.desktop.manifest.input_interest.pointer_axis
                            && vertical.is_finite()
                            && vertical != 0.0
                        {
                            self.dispatch_desktop_event(DesktopEvent::PointerAxis { vertical });
                        }
                    }
                    InputMessage::TouchSource {
                        device,
                        time,
                        input,
                    } => {
                        self.apply_pointer_motion(&mut pending_motion);
                        self.route_touch(device, time, *input);
                    }
                    InputMessage::TabletDevices { event } => self.handle_tablet_inventory(event),
                    InputMessage::TabletTool { input, output } => {
                        self.apply_pointer_motion(&mut pending_motion);
                        self.route_tablet(input, output);
                    }
                    InputMessage::InputDeviceRemoved { device } => {
                        self.cancel_direct_input(
                            Some(device),
                            crate::desktop_protocol::InputCancelReason::DeviceRemoved,
                        );
                        if device != 0 {
                            self.dispatch_desktop_event(DesktopEvent::InputRouting {
                                input: crate::desktop_protocol::InputRoutingEvent::DeviceRemoved {
                                    device,
                                },
                            });
                        }
                    }
                    input @ (InputMessage::TouchDown { .. }
                    | InputMessage::TouchMotion { .. }
                    | InputMessage::TouchUp { .. }
                    | InputMessage::TouchCancel
                    | InputMessage::TouchFrame) => {
                        self.apply_pointer_motion(&mut pending_motion);
                        let time = match &input {
                            InputMessage::TouchDown { time, .. }
                            | InputMessage::TouchMotion { time, .. }
                            | InputMessage::TouchUp { time, .. } => u64::from(*time) * 1000,
                            _ => 0,
                        };
                        self.route_touch(
                            super::hardware_touch::LEGACY_TOUCH_DEVICE,
                            crate::desktop_protocol::InputTime {
                                epoch: self.wayland.desktop_keyboard.epoch,
                                micros: time,
                            },
                            input,
                        );
                    }
                    InputMessage::GestureSwipeBegin { fingers, time }
                        if self.wayland.desktop_claims_swipe(fingers) =>
                    {
                        // The whole swipe is the desktop's: nothing of it
                        // reaches the program under the pointer, which is
                        // never told one began.
                        self.apply_pointer_motion(&mut pending_motion);
                        self.wayland.pointer_swipe_routed = None;
                        self.wayland.desktop_swipe = true;
                        self.dispatch_touchpad_swipe(TouchpadSwipeStage::Begin { fingers }, time);
                    }
                    InputMessage::GestureSwipeUpdate { delta, time }
                        if self.wayland.desktop_swipe =>
                    {
                        self.apply_pointer_motion(&mut pending_motion);
                        self.dispatch_touchpad_swipe(
                            TouchpadSwipeStage::Update {
                                dx: delta.x,
                                dy: delta.y,
                            },
                            time,
                        );
                    }
                    InputMessage::GestureSwipeEnd { cancelled, time }
                        if self.wayland.desktop_swipe =>
                    {
                        self.apply_pointer_motion(&mut pending_motion);
                        self.wayland.desktop_swipe = false;
                        self.dispatch_touchpad_swipe(TouchpadSwipeStage::End { cancelled }, time);
                    }
                    InputMessage::GestureSwipeBegin { fingers, time } => {
                        self.apply_pointer_motion(&mut pending_motion);
                        self.wayland
                            .synchronize_pointer_focus(time, PointerRouteChange::DesktopMoved);
                        self.wayland.pointer_swipe_routed = (!self
                            .wayland
                            .desktop_claims_pointer_at(self.wayland.pointer_positions.input)
                            && (self.wayland.pointer.is_grabbed()
                                || self
                                    .wayland
                                    .desktop_owned_window_at(self.wayland.pointer_positions.input)
                                    .is_none()))
                        .then_some(time);
                        if self.wayland.pointer_swipe_routed.is_some() {
                            self.wayland.flush_pending_pointer_motion(true);
                            let pointer = self.wayland.pointer.clone();
                            pointer.gesture_swipe_begin(
                                &mut self.wayland,
                                &SeatGestureSwipeBeginEvent {
                                    serial: SERIAL_COUNTER.next_serial(),
                                    time,
                                    fingers,
                                },
                            );
                        }
                    }
                    InputMessage::GestureSwipeUpdate { delta, time } => {
                        self.apply_pointer_motion(&mut pending_motion);
                        if self.wayland.pointer_swipe_routed.is_some() {
                            self.wayland.pointer_swipe_routed = Some(time);
                            let pointer = self.wayland.pointer.clone();
                            pointer.gesture_swipe_update(
                                &mut self.wayland,
                                &SeatGestureSwipeUpdateEvent {
                                    time,
                                    delta: (delta.x, delta.y).into(),
                                },
                            );
                        }
                    }
                    InputMessage::GestureSwipeEnd { cancelled, time } => {
                        self.apply_pointer_motion(&mut pending_motion);
                        if self.wayland.pointer_swipe_routed.take().is_some() {
                            let pointer = self.wayland.pointer.clone();
                            pointer.gesture_swipe_end(
                                &mut self.wayland,
                                &SeatGestureSwipeEndEvent {
                                    serial: SERIAL_COUNTER.next_serial(),
                                    time,
                                    cancelled,
                                },
                            );
                        }
                    }
                    InputMessage::GesturePinchBegin { fingers, time } => {
                        self.apply_pointer_motion(&mut pending_motion);
                        self.wayland
                            .synchronize_pointer_focus(time, PointerRouteChange::DesktopMoved);
                        self.wayland.pointer_pinch_routed = (!self
                            .wayland
                            .desktop_claims_pointer_at(self.wayland.pointer_positions.input)
                            && (self.wayland.pointer.is_grabbed()
                                || self
                                    .wayland
                                    .desktop_owned_window_at(self.wayland.pointer_positions.input)
                                    .is_none()))
                        .then_some(time);
                        if self.wayland.pointer_pinch_routed.is_some() {
                            self.wayland.flush_pending_pointer_motion(true);
                            let pointer = self.wayland.pointer.clone();
                            pointer.gesture_pinch_begin(
                                &mut self.wayland,
                                &SeatGesturePinchBeginEvent {
                                    serial: SERIAL_COUNTER.next_serial(),
                                    time,
                                    fingers,
                                },
                            );
                        }
                    }
                    InputMessage::GesturePinchUpdate {
                        delta,
                        scale,
                        rotation,
                        time,
                    } => {
                        self.apply_pointer_motion(&mut pending_motion);
                        if self.wayland.pointer_pinch_routed.is_some() {
                            self.wayland.pointer_pinch_routed = Some(time);
                            let pointer = self.wayland.pointer.clone();
                            pointer.gesture_pinch_update(
                                &mut self.wayland,
                                &SeatGesturePinchUpdateEvent {
                                    time,
                                    delta: (delta.x, delta.y).into(),
                                    scale,
                                    rotation,
                                },
                            );
                        }
                    }
                    InputMessage::GesturePinchEnd { cancelled, time } => {
                        self.apply_pointer_motion(&mut pending_motion);
                        if self.wayland.pointer_pinch_routed.take().is_some() {
                            let pointer = self.wayland.pointer.clone();
                            pointer.gesture_pinch_end(
                                &mut self.wayland,
                                &SeatGesturePinchEndEvent {
                                    serial: SERIAL_COUNTER.next_serial(),
                                    time,
                                    cancelled,
                                },
                            );
                        }
                    }
                    InputMessage::Key {
                        device,
                        key,
                        state,
                        time,
                        press_sequence,
                    } => {
                        if state == KeyState::Pressed {
                            self.wayland.invalidate_assisted_pointer_context();
                        }
                        self.apply_pointer_motion(&mut pending_motion);
                        self.process_keyboard_input(&device, key, state, time, press_sequence);
                    }
                    InputMessage::PointerDevices {
                        request,
                        inventory,
                        error,
                    } => {
                        self.wayland
                            .note_assisted_pointer_device_map(inventory.serial);
                        self.apply_pointer_motion(&mut pending_motion);
                        self.dispatch_desktop_event(DesktopEvent::PointerDevices {
                            request,
                            inventory,
                            error,
                        });
                    }
                    InputMessage::DeviceRemoved { device, keyboard } => {
                        if keyboard {
                            self.release_removed_keyboard(&device);
                            self.dispatch_desktop_event(DesktopEvent::KeyboardChanged);
                        }
                    }
                    InputMessage::DevicePolicyFailed { device, error } => {
                        error!(event = "input_policy_failed", id = %device, error = %error);
                        self.running.store(false, Ordering::SeqCst);
                        return;
                    }
                }
            }
            if motion {
                self.abandon_input_admission();
            } else {
                self.close_input_admission();
            }
        }
        self.apply_pointer_motion(&mut pending_motion);
        if !visited.is_empty() {
            // A DnD icon can straddle an output seam while its hotspot stays on one side, so damage
            // every output its old or new tree touches; generation answers motion per page flip so
            // its scene has not changed yet.
            let dnd_icon_regions = visited
                .iter()
                .filter_map(|point| self.wayland.client_dnd_icon_snapshot_at(*point))
                .map(|icon| icon.rectangle)
                .collect::<Vec<_>>();
            let client_cursor_regions = visited
                .iter()
                .filter_map(|point| {
                    self.wayland
                        .visible_client_cursor_surface_snapshot_at(*point)
                })
                .map(|cursor| cursor.rectangle)
                .collect::<Vec<_>>();
            self.redraw_outputs(|output| {
                visited.iter().any(|point| output.contains(*point))
                    || dnd_icon_regions
                        .iter()
                        .any(|icon| rectangles_intersect(*icon, output))
                    || client_cursor_regions
                        .iter()
                        .any(|cursor| rectangles_intersect(*cursor, output))
            });
        }
        if world_clicked {
            self.redraw_worlds();
        }
        // Process the complete physical-input batch before deciding every
        // shortcut key is released. A release followed by another press in
        // the same drain must not open a commit window between the two.
        self.maybe_reload_desktop();
        self.forward_pointer_assistance();
    }

    fn next_input_message(&mut self) -> Option<InputMessage> {
        if let Some(made) = self.synthetic_input.pop_front() {
            return Some(made);
        }
        match self.input.next_message() {
            Ok(message) => Some(message),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                error!(
                    event = "input_thread_lost",
                    "the pointer input thread ended; this session can no longer be typed into or clicked"
                );
                self.running.store(false, Ordering::SeqCst);
                None
            }
        }
    }

    /// Single convergence point for pointer constraint state on this thread; all callers update
    /// state and defer here (one lookup, skipped if no client ever requested constraints).
    pub(super) fn synchronize_pointer_constraint(&mut self) {
        if !self.wayland.pointer_constraints_asked {
            return;
        }
        // A hold the desktop has stopped borrowing comes back before anything
        // else is read, so that the answer below is worked out with the
        // pointer standing where its program is still holding it.
        if !self.wayland.pointer_borrowed() {
            self.return_lent_pointer();
        }
        let candidate = self.wayland.pointer_constraint_candidate();
        if let Some(granted) = self.wayland.granted_pointer_constraint.clone() {
            if candidate
                .as_ref()
                .is_none_or(|candidate| candidate.surface != granted.surface)
            {
                self.release_pointer_constraint(&granted);
            }
        }
        let Some(candidate) = candidate else {
            return;
        };
        let pointer = self.wayland.pointer.clone();
        if self.wayland.pointer_borrowed() {
            self.lend_pointer_constraint(&candidate, &pointer);
            return;
        }
        let resting = self.wayland.pointer_positions.input;
        // The client's own units per desktop pixel: its server's device scale
        // over the factor its picture is shown at.
        let client_scale = self.wayland.surface_client_scale(&candidate.surface) / candidate.scale;
        let limit = with_pointer_constraint(&candidate.surface, &pointer, |constraint| {
            let constraint = constraint?;
            let region = pointer_constraint_region(
                constraint.region(),
                candidate.origin,
                candidate.bounds,
                client_scale,
            );
            if !pointer_constraint_may_be_granted(constraint.is_active(), &region, resting) {
                return None;
            }
            let limit = match &*constraint {
                PointerConstraint::Locked(_) => PointerLimit::Locked,
                PointerConstraint::Confined(_) => PointerLimit::Confined(region),
            };
            if !constraint.is_active() {
                constraint.activate();
                info!(
                    event = "pointer_constraint_granted",
                    held = match limit {
                        PointerLimit::Locked => "locked",
                        PointerLimit::Confined(_) => "confined",
                    }
                );
            }
            Some(limit)
        });
        let Some(limit) = limit else {
            if let Some(granted) = self
                .wayland
                .granted_pointer_constraint
                .clone()
                .filter(|granted| granted.surface == candidate.surface)
            {
                self.release_pointer_constraint(&granted);
            }
            return;
        };
        self.wayland.granted_pointer_constraint = Some(GrantedPointerConstraint {
            surface: candidate.surface,
            origin: candidate.origin,
            client_scale,
            lent_from: None,
        });
        if let Some(moved) = self.model.limit_pointer(Some(limit)) {
            self.follow_pointer_the_broker_moved(moved);
        }
    }

    /// Temporarily removes the physical pointer limit for the desktop while keeping the client's
    /// constraint active and its reported position frozen; if the client releases mid-borrow,
    /// nothing is returned.
    fn lend_pointer_constraint(
        &mut self,
        candidate: &PointerConstraintCandidate,
        pointer: &PointerHandle<WaylandState>,
    ) {
        let Some(granted) = self
            .wayland
            .granted_pointer_constraint
            .clone()
            .filter(|granted| granted.surface == candidate.surface)
        else {
            return;
        };
        let held = with_pointer_constraint(&candidate.surface, pointer, |constraint| {
            constraint.is_some_and(|constraint| constraint.is_active())
        });
        if !held {
            self.release_pointer_constraint(&granted);
            return;
        }
        if granted.lent_from.is_some() {
            return;
        }
        let from = self.model.pointer();
        if let Some(granted) = self.wayland.granted_pointer_constraint.as_mut() {
            granted.lent_from = Some(from);
        }
        // Letting a limit go never moves the pointer.
        let _ = self.model.limit_pointer(None);
        info!(event = "pointer_constraint_lent");
    }

    /// Restores a lent pointer to the position where the client held it and resumes client motion;
    /// normal constraint settlement then re-applies the limit or releases it.
    fn return_lent_pointer(&mut self) {
        let Some(from) = self
            .wayland
            .granted_pointer_constraint
            .as_mut()
            .and_then(|granted| granted.lent_from.take())
        else {
            return;
        };
        info!(event = "pointer_constraint_returned");
        // Put back and stopped in one step, so a hand still moving the mouse
        // cannot move it between the two. The program's own limit replaces
        // the lock below, from exactly this place.
        if let Some(moved) = self.model.place_and_lock_pointer(from.x, from.y) {
            self.follow_pointer_the_broker_moved(moved);
        }
    }

    /// Honors the client's `cursor_position_hint` on release because locked clients hide the real
    /// cursor and draw their own elsewhere; leaving the pointer at the frozen lock point would warp
    /// it away.
    fn release_pointer_constraint(&mut self, granted: &GrantedPointerConstraint) {
        self.wayland.granted_pointer_constraint = None;
        let _ = self.model.limit_pointer(None);
        let alive = granted.surface.alive();
        let retained = alive && self.wayland.retains_input_focus(&granted.surface);
        // A hold that ends while it is lent leaves the pointer to the desktop
        // that borrowed it, wherever the hand has taken it since.
        let lent = granted.lent_from.is_some();
        let mut announced = false;
        let mut hint = None;
        if alive && !retained {
            self.wayland.flush_pending_pointer_motion(true);
            let pointer = self.wayland.pointer.clone();
            (announced, hint) = with_pointer_constraint(&granted.surface, &pointer, |constraint| {
                let Some(constraint) = constraint else {
                    // Client destroyed its constraint (how an X server ends an emulated warp);
                    // nothing is owed to the gone object and release already ran above.
                    return (false, None);
                };
                let hint = match &*constraint {
                    PointerConstraint::Locked(locked) => locked.cursor_position_hint(),
                    PointerConstraint::Confined(_) => None,
                };
                // Deactivate the constraint before warping so the client removes its cursor before
                // ours appears; read the position hint even if already deactivated (e.g., by a
                // window raised over it).
                let announced = constraint.is_active();
                if announced {
                    constraint.deactivate();
                }
                (announced, hint)
            });
        }
        // Always log release—even when the surface died or the client destroyed its constraint—so
        // acquire/release trace events stay paired.
        let hint = hint.filter(|_| !lent);
        info!(
            event = "pointer_constraint_released",
            announced,
            placed = hint.is_some(),
            withdrawn = !alive,
            retained,
            lent
        );
        let Some(hint) = hint else {
            return;
        };
        let placed = released_pointer_position(granted.origin, hint, granted.client_scale);
        if let Some(moved) = self.model.set_pointer_absolute(placed.x, placed.y) {
            self.follow_pointer_the_broker_moved(moved);
        }
    }

    fn follow_pointer_the_broker_moved(&mut self, moved: crate::model::PointerMove) {
        let previous_client_cursor = self
            .wayland
            .visible_client_cursor_surface_snapshot_at(moved.previous);
        self.wayland.pointer_positions.deliver(moved.current);
        self.wayland
            .synchronize_pointer_focus(0, PointerRouteChange::PointerMoved);
        self.wayland
            .damage_client_cursor_transition_from(previous_client_cursor);
        self.redraw_outputs(|output| {
            output_shows_pointer_move(output, moved.previous, moved.current)
        });
    }

    /// Dispatches a claimed touchpad swipe step to the generation on the same clock used for touch
    /// events.
    pub(super) fn dispatch_touchpad_swipe(&mut self, stage: TouchpadSwipeStage, time: u32) {
        self.dispatch_desktop_event(DesktopEvent::TouchpadSwipe {
            stage,
            source_time: crate::desktop_protocol::InputTime {
                epoch: self.wayland.desktop_keyboard.epoch,
                micros: u64::from(time) * 1000,
            },
        });
    }

    /// The measurement key of the display `position` stands on: the one whose
    /// cursor plane carries a pointer there. A mirror shows the same place but
    /// is never the display that owes it.
    fn output_key_under(&self, position: crate::model::Point) -> Option<String> {
        let surfaces = self
            .devices
            .values()
            .flat_map(|device| device.surfaces.values());
        #[cfg(test)]
        let surfaces = surfaces.chain(self.virtual_outputs.values());
        surfaces
            .filter(|surface| surface.mirror_of.is_none())
            .filter(|surface| surface.rectangle.contains(position))
            .map(|surface| performance::normalized_key(&surface.output.name()))
            .next()
    }

    fn apply_pointer_motion(&mut self, pending: &mut PendingPointerInput) {
        let delivered = pending
            .relative
            .take()
            .is_some_and(|relative| self.wayland.deliver_relative_pointer_motion(relative));
        let Some((position, time)) = pending.position.take() else {
            self.input_consumption.routed_motion(false);
            if delivered {
                // Nothing else will close the frame this motion belongs to,
                // because no position followed it to close one.
                let pointer = self.wayland.pointer.clone();
                pointer.frame(&mut self.wayland);
            }
            return;
        };
        let previous_client_cursor = self.wayland.visible_client_cursor_surface_snapshot();
        // Start cursor latency timing right before delivering the new canonical position; it ends
        // when that display's next frame places the cursor on its plane.
        performance::cursor_moved(self.output_key_under(position).as_deref());
        self.wayland.pointer_positions.deliver(position);
        self.note_world_pointer_motion(position);
        self.touch_cursor_fun();
        self.note_cursor_fun_motion(position);
        let framed = self
            .wayland
            .synchronize_pointer_focus(time, PointerRouteChange::PointerMoved);
        if delivered && !framed {
            let pointer = self.wayland.pointer.clone();
            pointer.frame(&mut self.wayland);
        }
        self.wayland
            .damage_client_cursor_transition_from(previous_client_cursor);
        self.input_consumption
            .routed_motion(self.wayland.desktop.manifest.input_interest.pointer_motion);
        if self.wayland.desktop.manifest.input_interest.pointer_motion
            && std::mem::replace(&mut self.desktop_motion_owed, true)
        {
            performance::recorder().increment(Counter::PointerMotionsCoalesced);
        }
    }

    /// Ends the pointer thread, closing every device it opened through the
    /// session that is about to go away with it.
    pub(super) fn stop_input(&mut self) {
        self.input.stop(&mut self.session);
    }

    fn process_keyboard_input(
        &mut self,
        device_id: &str,
        keycode: Keycode,
        state: KeyState,
        time: u32,
        press_sequence: u64,
    ) {
        if !record_keyboard_transition(&mut self.pressed_keys, device_id, keycode, state) {
            return;
        }
        self.route_keyboard_event(keycode, state, time, press_sequence);
    }

    fn release_removed_keyboard(&mut self, device_id: &str) {
        self.retire_virtual_input();
        // Removal breaks physical continuity even when this device held no
        // keys. Retire capture before the generation can answer that change.
        self.wayland.stop_keyboard_delivery(true, true);
        self.wayland.desktop_keyboard.epoch = self.wayland.desktop_keyboard.epoch.wrapping_add(1);
        self.wayland.desktop_keyboard.map_epoch =
            self.wayland.desktop_keyboard.map_epoch.wrapping_add(1);
        // The epoch says continuity of held input is lost, and keys kept for a
        // launch are held input.
        self.wayland
            .discard_keyboard_hold(keyboard_hold::HoldDiscard::KeyboardChanged);
        let removed = self.pressed_keys.remove(device_id).unwrap_or_default();
        for keycode in removed {
            // The release sent below is the broker's, not a hand's: the
            // keyboard went away with the key still down.
            self.wayland
                .abandon_held_user_intents(PhysicalGesture::Key(keycode.raw()));
            if !self
                .pressed_keys
                .values()
                .any(|pressed| pressed.contains(&keycode))
            {
                self.route_keyboard_event(keycode, KeyState::Released, 0, 0);
            }
        }
    }

    /// Queues keys in press order for generation policy before client delivery, bounded by
    /// `MAX_QUEUED_KEYS` (dropping excess presses/releases). Permanent keys (reload/VT switch)
    /// execute immediately from physical state even if the generation is stalled; `press_sequence`
    /// is 0 for releases.
    fn route_keyboard_event(
        &mut self,
        keycode: Keycode,
        state: KeyState,
        time: u32,
        press_sequence: u64,
    ) {
        if state == KeyState::Released && self.desktop_work.refused_keys.remove(&keycode) {
            self.note_input_generation(false);
            return;
        }
        if state == KeyState::Released {
            self.desktop_work.retire_key_activation(keycode);
            if let Some(stroke) = self.wayland.sticky_modifiers.strokes.get_mut(&keycode) {
                stroke.activation = None;
            }
        }
        self.wayland.refresh_keyboard_delivery();
        let delivery = self.wayland.delivery_route();
        let physical_modifiers = self.physical_shortcut_modifiers();
        let permanent = self.physical_permanent_key(keycode, state, physical_modifiers);
        let early = self
            .desktop_work
            .busy()
            .then(|| permanent.clone())
            .flatten()
            .or_else(|| self.physical_delivery_release(keycode, state, physical_modifiers));
        if let Some(action) = &early {
            info!(event = "permanent_key_ahead_of_desktop", ?action);
            self.execute_broker_keyboard_action(Some(action.clone()));
        }
        if state == KeyState::Pressed && self.desktop_work.key_budget_spent() {
            if !std::mem::replace(&mut self.desktop_work.key_refusal_reported, true) {
                warn!(
                    event = "keys_dropped_desktop_backlog",
                    budget = generation_stream::MAX_QUEUED_KEYS,
                    "keys arrived faster than the desktop answered them; further presses are dropped until it catches up"
                );
            }
            self.desktop_work.refused_keys.insert(keycode);
            self.note_input_generation(false);
            return;
        }
        if state == KeyState::Pressed {
            self.desktop_work.key_refusal_reported = false;
        }
        self.queue_desktop_work(DesktopWork::Key(QueuedKey {
            physical_modifiers: Some(physical_modifiers),
            delivery,
            remote: None,
            keycode,
            state,
            time,
            press_sequence,
            early,
            permanent,
            epoch: self.desktop_work.key_epoch,
        }));
    }

    /// Permanent actions use only physically held modifiers, projected through
    /// the accepted keymap even while earlier keys wait for the generation.
    fn physical_permanent_key(
        &self,
        keycode: Keycode,
        state: KeyState,
        physical: ShortcutModifiers,
    ) -> Option<KeyboardAction> {
        broker_keyboard_action(
            &ModifiersState {
                ctrl: physical.ctrl,
                alt: physical.alt,
                shift: physical.shift,
                logo: physical.logo,
                ..ModifiersState::default()
            },
            keycode.raw(),
            state,
        )
    }

    fn physical_shortcut_modifiers(&mut self) -> ShortcutModifiers {
        let keyboard = self.wayland.keyboard.clone();
        let physical_keys = &self.pressed_keys;
        keyboard.with_xkb_state(&mut self.wayland, |context| {
            let accepted = context.xkb().lock().unwrap();
            // The projection's temporary state and every keymap reference die
            // before this guard; none crosses Smithay's XKB ownership boundary.
            physical_modifiers::project_physical_modifiers(
                unsafe { accepted.keymap() },
                physical_keys.values().flatten().copied(),
            )
        })
    }

    /// The standing generation declares this gesture. Only physical devices
    /// contribute its modifiers; emulated keymaps cannot release or renew a lease.
    fn physical_delivery_release(
        &self,
        keycode: Keycode,
        state: KeyState,
        modifiers: ShortcutModifiers,
    ) -> Option<KeyboardAction> {
        if state != KeyState::Pressed {
            return None;
        }
        let lease = self.wayland.keyboard_delivery.lease?;
        lease
            .release
            .matches(keycode.raw().checked_sub(8)?, modifiers)
            .then_some(KeyboardAction::RevokeKeyboardLease)
    }

    pub(super) fn begin_queued_key(
        &mut self,
        queued: QueuedKey,
        input: Option<u64>,
        activation: Option<ResponseActivationEvidence>,
    ) {
        let QueuedKey {
            physical_modifiers,
            delivery,
            remote,
            keycode,
            state,
            time,
            press_sequence,
            early,
            permanent,
            epoch,
        } = queued;
        if remote.is_some_and(|id| {
            !self.input_stream_current(id) || epoch != self.desktop_work.key_epoch
        }) {
            self.finish_input_work(input, false);
            return;
        }
        self.refresh_delivery_routing();
        let delivery_stale = delivery.is_some() && delivery != self.wayland.delivery_route();
        let source = remote.map_or(crate::desktop_protocol::KeyInputSource::Physical, |input| {
            crate::desktop_protocol::KeyInputSource::Remote { input }
        });
        if !self.key_input_source_current(source) {
            self.finish_input_work(input, false);
            return;
        }
        // Remote ownership is admitted by its processed grant ledger, never
        // by recording an injected key as a physical keyboard transition.
        let held_before = self.processed_key_held(keycode);
        if let Some(input) = remote {
            self.input_stream_key_processed(
                input,
                keycode.raw().saturating_sub(8),
                state == KeyState::Pressed,
            );
        } else {
            self.input_routing.physical_transition(keycode, state);
        }
        let native_transition = held_before != self.processed_key_held(keycode);
        let press_serial = if remote.is_none() {
            self.sticky_keys_before(keycode, state, delivery, native_transition)
        } else {
            0
        };
        if remote.is_none() && !native_transition && state == KeyState::Released {
            // The real gesture ended, but no native Up was delivered. A later
            // synthetic cleanup must not refresh this physical press's evidence.
            self.wayland
                .abandon_held_user_intents(PhysicalGesture::Key(keycode.raw()));
        }
        let control_paused = remote.is_none()
            && state == KeyState::Pressed
            && self
                .wayland
                .focused_window
                .is_some_and(|window| self.wayland.pause_window_control_at(window));
        // Key evaluation uses the already-published desktop environment; rebuilding output state
        // here would re-announce every surface's outputs twice per keystroke.
        let keyboard = self.wayland.keyboard.clone();
        // Shift going down on its own changes nothing a window would redraw,
        // so no frame is ever read as the answer to a bare modifier.
        let mut modifier_key = false;
        // What the seat's modifiers are before this key moves them, which is
        // what a key kept for a launch is later delivered under.
        let modifiers_before = keyboard.modifier_state();
        let (disposition, mods_changed) = if native_transition {
            keyboard.input_intercept(
                &mut self.wayland,
                keycode,
                state,
                |wayland, modifiers, keysym| {
                    modifier_key = keysym.modified_sym().is_modifier_key();
                    // Smithay's libinput backend converts Linux evdev codes to XKB
                    // codes by adding the protocol-defined offset of eight.
                    if wayland.desktop_keyboard.group != modifiers.serialized.layout_effective {
                        wayland.desktop_keyboard.epoch = wayland
                            .desktop_keyboard
                            .epoch
                            .checked_add(1)
                            .expect("keyboard lifetime exhausted");
                    }
                    wayland.desktop_keyboard.group = modifiers.serialized.layout_effective;
                    wayland.desktop_keyboard.num_lock = modifiers.num_lock;
                    wayland.desktop_keyboard.caps_lock = modifiers.caps_lock;
                    wayland.desktop_keyboard.other_modifiers =
                        modifiers.iso_level3_shift || modifiers.iso_level5_shift;
                    wayland.desktop_keyboard.timestamp_millis =
                        extend_keyboard_timestamp(wayland.desktop_keyboard.timestamp_millis, time);
                    let evdev_code = keycode.raw().checked_sub(8);
                    // Control chars are filtered out of `typed` so keysym `key_char()` never
                    // appends unprintable bytes to shell fields; Return/Backspace/Escape/Tab are
                    // read layout-independently by keycode.
                    let typed = keysym
                        .modified_sym()
                        .key_char()
                        .filter(|character| !character.is_control());
                    let key = evdev_code.map(|evdev_code| KeyPress {
                        press_serial,
                        physical_modifiers,
                        keysym: keysym.modified_sym().raw(),
                        other_modifiers: modifiers.iso_level3_shift || modifiers.iso_level5_shift,
                        modifiers: ShortcutModifiers {
                            ctrl: modifiers.ctrl,
                            alt: modifiers.alt,
                            shift: modifiers.shift,
                            logo: modifiers.logo,
                        },
                        evdev_code,
                        state: match state {
                            KeyState::Pressed => ShortcutKeyState::Pressed,
                            KeyState::Released => ShortcutKeyState::Released,
                        },
                        broker_owned: false,
                        remote: remote.is_some(),
                        text: typed,
                    });
                    if delivery_stale && early.is_none() && permanent.is_none() {
                        if state == KeyState::Pressed && remote.is_none() {
                            wayland.intercepted_keys.entry(keycode).or_insert(true);
                        }
                        return KeyDisposition::Kept {
                            key: key.map(|key| KeyPress {
                                broker_owned: true,
                                ..key
                            }),
                            action: None,
                        };
                    }
                    // Releases of intercepted keys never reach the client (which never saw the
                    // press) or ask for routing, but still notify the generation with matching
                    // `broker_owned` so shell text fields stop repeating.
                    if remote.is_none() && state == KeyState::Released {
                        if let Some(broker_owned) = wayland.intercepted_keys.remove(&keycode) {
                            return KeyDisposition::Kept {
                                key: key.map(|key| KeyPress {
                                    broker_owned,
                                    ..key
                                }),
                                action: None,
                            };
                        }
                    }
                    let permanent = remote
                        .is_none()
                        .then(|| early.clone().or_else(|| permanent.clone()))
                        .flatten();
                    if let Some(action) = permanent {
                        wayland.intercepted_keys.insert(keycode, true);
                        // Permanent keys never reach clients or wait for routing, but still notify
                        // the generation so a subsequent modifier release is not misinterpreted as
                        // a standalone keystroke.
                        return KeyDisposition::Kept {
                            key: key.map(|key| KeyPress {
                                broker_owned: true,
                                ..key
                            }),
                            // Carried out once: a key that already acted on
                            // arrival does not act again.
                            action: early.is_none().then_some(action),
                        };
                    }
                    match key {
                        Some(key) => KeyDisposition::Decide {
                            key: KeyPress {
                                broker_owned: control_paused,
                                ..key
                            },
                            modifiers: *modifiers,
                        },
                        None => KeyDisposition::Forward,
                    }
                },
            )
        } else {
            // Another source already holds this keycode, so skip XKB/sticky updates while still
            // reporting this source's ownership transition to the generation; native delivery uses
            // the eligible source union.
            self.wayland.desktop_keyboard.timestamp_millis =
                extend_keyboard_timestamp(self.wayland.desktop_keyboard.timestamp_millis, time);
            let key = self
                .current_key_translation(keycode, state)
                .map(|(key, modifier)| {
                    modifier_key = modifier;
                    KeyPress {
                        press_serial,
                        physical_modifiers,
                        remote: remote.is_some(),
                        ..key
                    }
                });
            let permanent = remote
                .is_none()
                .then(|| early.clone().or_else(|| permanent.clone()))
                .flatten();
            let disposition = if let Some(action) = permanent {
                KeyDisposition::Kept {
                    key: key.map(|key| KeyPress {
                        broker_owned: true,
                        ..key
                    }),
                    action: early.is_none().then_some(action),
                }
            } else if delivery_stale {
                KeyDisposition::Kept {
                    key: key.map(|key| KeyPress {
                        broker_owned: true,
                        ..key
                    }),
                    action: None,
                }
            } else if let Some(broker_owned) = (remote.is_none() && state == KeyState::Released)
                .then(|| self.wayland.intercepted_keys.remove(&keycode))
                .flatten()
            {
                // Physical interception ends with that physical source; an
                // eligible OSK hold has independent native delivery ownership.
                KeyDisposition::Kept {
                    key: key.map(|key| KeyPress {
                        broker_owned,
                        ..key
                    }),
                    action: None,
                }
            } else {
                match key {
                    Some(key) => KeyDisposition::Decide {
                        key: KeyPress {
                            broker_owned: control_paused,
                            ..key
                        },
                        modifiers: modifiers_before,
                    },
                    None => KeyDisposition::Forward,
                }
            };
            (disposition, false)
        };
        if remote.is_none() && native_transition {
            self.sticky_keys_after(keycode, state);
        }
        if delivery_stale
            && self
                .wayland
                .sticky_modifiers
                .strokes
                .get(&keycode)
                .is_some_and(|stroke| stroke.serial == press_serial)
        {
            self.wayland.sticky_modifiers.strokes.remove(&keycode);
        }
        if remote.is_none()
            && state == KeyState::Pressed
            && !modifier_key
            && !control_paused
            && matches!(
                &disposition,
                KeyDisposition::Decide { .. }
                    | KeyDisposition::Kept {
                        key: Some(KeyPress {
                            broker_owned: false,
                            ..
                        }),
                        ..
                    }
            )
        {
            if let Some(stroke) = self.wayland.sticky_modifiers.strokes.get_mut(&keycode) {
                if stroke.serial == press_serial {
                    stroke.activation = activation;
                }
            }
        }
        let decision = |decides, modifiers| KeyDecision {
            source,
            delivery,
            remote,
            keycode,
            press_serial,
            press_sequence,
            state,
            time,
            mods_changed,
            modifiers_before,
            modifiers,
            control_paused,
            modifier_key,
            epoch,
            decides,
        };
        match disposition {
            KeyDisposition::Forward => {
                self.forward_key(&decision(true, modifiers_before));
                self.finish_input_work(input, true);
            }
            KeyDisposition::Kept { key, action } => {
                if let Some(key) = key.filter(|key| {
                    !delivery_stale && key.broker_owned && key.state == ShortcutKeyState::Pressed
                }) {
                    self.accept_key(key.evdev_code, key.press_serial);
                }
                if state == KeyState::Released {
                    self.forward_key(&decision(false, modifiers_before));
                } else if remote.is_none() {
                    self.note_key_withheld(keycode, state);
                }
                if state == KeyState::Released {
                    self.forward_native_modifiers(mods_changed);
                }
                self.execute_broker_keyboard_action(action);
                match key {
                    Some(key) if self.desktop_generation_askable() => {
                        #[cfg(test)]
                        self.observe_physical_key_notification(key);
                        self.send_desktop_key(key, decision(false, modifiers_before), input);
                    }
                    _ => self.finish_input_work(input, self.wayland.desktop_error.is_none()),
                }
            }
            KeyDisposition::Decide { key, modifiers } => {
                let decision = decision(true, modifiers);
                if !self.desktop_generation_askable() {
                    // Bypass unaskable generations (already failed, or not yet given their desktop)
                    // and forward keys directly; otherwise follow-up keys would bury the original
                    // failure or fail on unready state.
                    self.decide_key(&decision, false);
                    self.finish_input_work(input, false);
                } else if state == KeyState::Released {
                    // Never delay a Release waiting on generation policy, or clients will
                    // auto-repeat the held key.
                    self.decide_key(&decision, false);
                    #[cfg(test)]
                    self.observe_physical_key_notification(key);
                    self.send_desktop_key(
                        key,
                        KeyDecision {
                            decides: false,
                            ..decision
                        },
                        input,
                    );
                } else {
                    #[cfg(test)]
                    self.observe_physical_key_notification(key);
                    self.send_desktop_key(key, decision, input);
                }
            }
        }
    }

    #[cfg(test)]
    fn observe_physical_key_notification(&mut self, key: KeyPress) {
        if key.remote {
            return;
        }
        if let Some(events) = &mut self.headless_input_events {
            assert!(
                events.len() < generation_stream::MAX_QUEUED_DESKTOP_WORK,
                "headless input-event observation overflowed"
            );
            events.push(headless::input_probe::InputAdmission::physical(key));
        }
    }

    pub(super) fn finish_key_decision(
        &mut self,
        before: &DesktopState,
        decision: KeyDecision,
        answer: Result<GenerationAnswer>,
        activation: &mut ResponseActivationContext,
    ) -> bool {
        if decision.remote.is_some_and(|id| {
            !self.input_streams.contains_key(&id)
                || decision.epoch != self.desktop_work.key_epoch
                || !self.input_stream_admissible()
        }) {
            return false;
        }
        if !self.key_decision_source_current(&decision) {
            self.queue_desktop_work(DesktopWork::Reconcile);
            return false;
        }
        self.wayland.refresh_keyboard_delivery();
        if decision.delivery.is_some() && decision.delivery != self.wayland.delivery_route() {
            // A local release can overtake an outstanding generation request.
            // Retire its whole answer, including approval/focus/actions, rather
            // than only withholding the client's copy of the old keystroke.
            if self
                .wayland
                .sticky_modifiers
                .strokes
                .get(&decision.keycode)
                .is_some_and(|stroke| stroke.serial == decision.press_serial)
            {
                self.wayland
                    .sticky_modifiers
                    .strokes
                    .remove(&decision.keycode);
            }
            if decision.decides {
                self.decide_key(&decision, true);
            }
            self.finish_held_desktop_response();
            self.forward_client_events();
            return false;
        }
        let answered = match answer {
            Ok(GenerationAnswer::Key {
                state,
                action,
                consumed,
            }) => self
                .prepare_desktop_answer(before, state)
                .and_then(|state| {
                    state
                        .map(|state| PendingKeyOutcome::of(before, state, action))
                        .transpose()
                })
                .map(|outcome| (outcome, consumed)),
            Ok(GenerationAnswer::Event { .. } | GenerationAnswer::RuntimeExports(_)) => Err(
                anyhow!("desktop generation answered a key with an event update"),
            ),
            Err(error) => Err(error),
        };
        let (outcome, consumed) = match answered {
            Ok((outcome, consumed)) => (outcome, consumed),
            Err(error) => {
                self.desktop_generation_failed(before, "key", error);
                (None, false)
            }
        };
        // Deliver or withhold the client's key before applying the desktop's own outcome,
        // preserving the synchronous keymap-filter ordering.
        if decision.decides {
            self.decide_key(&decision, consumed);
        }
        if !consumed {
            // A key forwarded to a client cannot later be borrowed by a
            // delayed shell callback, even if the generation omitted its ack.
            if let Some(evdev_code) = decision.keycode.raw().checked_sub(8) {
                self.take_key_activation_evidence(evdev_code, decision.press_serial);
            }
        }
        let Some(outcome) = outcome else {
            return false;
        };
        let actions = match &outcome.action {
            DesktopAction::Batch { actions } => actions.as_slice(),
            action => std::slice::from_ref(action),
        };
        if actions
            .iter()
            .any(|action| matches!(action, DesktopAction::PrepareExecutable { .. }))
        {
            // Routing and decide_key above have already finished the physical
            // key. Busy resource admission rejects only its desktop proposal.
            return match self.with_registry_image_transaction(|runtime| {
                runtime.adopt_key_outcome(before, outcome, consumed, activation)
            }) {
                Ok(adopted) => adopted,
                Err(error) => {
                    error!(event = "executable_admission_refused", error = %format_args!("{error:#}"));
                    self.desktop_admission_notice();
                    self.finish_held_desktop_response();
                    false
                }
            };
        }
        self.adopt_key_outcome(before, outcome, consumed, activation)
    }

    fn adopt_key_outcome(
        &mut self,
        before: &DesktopState,
        mut outcome: PendingKeyOutcome,
        consumed: bool,
        activation: &mut ResponseActivationContext,
    ) -> bool {
        if !self.desktop_answer_can_apply(outcome.state.as_ref().unwrap_or(before)) {
            outcome.preferences.reject(
                &self.desktop_store,
                "The screen must finish locking before these preferences can be saved.",
            );
            return false;
        }
        if let Err(error) = outcome
            .preferences
            .reserve(&self.desktop_store)
            .and_then(|()| {
                outcome
                    .executables
                    .reserve(&self.executable_leases, &self.application_registry)
            })
        {
            error!(event = "tagged_preference_admission_refused", %error);
            self.desktop_admission_notice();
            self.finish_held_desktop_response();
            return false;
        }
        let applied = if let Some(state) = outcome.state.take() {
            let FittedAnswer {
                state,
                drawn_unseen,
            } = self.answer_against_current_desktop(before, state);
            if !self.desktop_answer_can_apply(&state) {
                return false;
            }
            match self.prepare_held_desktop_transition(state.appearance.held_desktop_frame) {
                Ok(()) => {
                    self.apply_desktop_state_with_resources(
                        &state,
                        &drawn_unseen,
                        &mut outcome.preferences,
                        &mut outcome.executables,
                    );
                    true
                }
                Err(error) => {
                    outcome.preferences.reject(
                        &self.desktop_store,
                        "The desktop could not finish this change. Preferences were not saved.",
                    );
                    self.desktop_admission_notice();
                    error!(
                        event = "held_desktop_frame_failed",
                        error = %format_args!("{error:#}"),
                        "the desktop remains live and the held-frame request was not applied"
                    );
                    false
                }
            }
        } else {
            if self.wayland.desktop_power.lock_required {
                outcome.preferences.reject(
                    &self.desktop_store,
                    "The screen must finish locking before these preferences can be saved.",
                );
            } else {
                outcome.executables.adopted(&self.executable_leases);
                self.synchronize_executable_snapshot();
                outcome
                    .preferences
                    .adopted(&self.desktop_store, self.display_trial.is_none());
            }
            self.aim_desktop_wake(outcome.wake_after_micros);
            true
        };
        if applied {
            if consumed {
                self.handle_desktop_action_in_context(
                    outcome.action,
                    &mut outcome.preferences,
                    &mut outcome.executables,
                    activation,
                );
            } else {
                self.handle_desktop_action_with_resources(
                    outcome.action,
                    &mut outcome.preferences,
                    &mut outcome.executables,
                );
            }
        }
        // As with an event response, a key that released a held frame may
        // crop it in this response's action and no later one.
        self.finish_held_desktop_response();
        self.forward_client_events();
        applied
    }

    pub(super) fn begin_virtual_key_decision(&mut self, mut decision: KeyDecision) -> KeyDecision {
        self.wayland.refresh_keyboard_delivery();
        decision.delivery = self.wayland.delivery_route();
        if decision.state == KeyState::Released {
            self.decide_key(&decision, false);
            decision.decides = false;
        }
        decision
    }

    fn key_decision_source_current(&self, decision: &KeyDecision) -> bool {
        matches!(
            decision.source,
            crate::desktop_protocol::KeyInputSource::Physical
        ) || (decision.epoch == self.desktop_work.key_epoch
            && self.key_input_source_current(decision.source))
    }

    pub(super) fn key_input_source_current(
        &self,
        source: crate::desktop_protocol::KeyInputSource,
    ) -> bool {
        match source {
            crate::desktop_protocol::KeyInputSource::Physical => true,
            crate::desktop_protocol::KeyInputSource::Virtual {
                source,
                origin,
                target,
            } => self.virtual_key_source_current(source, origin, target),
            crate::desktop_protocol::KeyInputSource::Remote { input } => {
                self.input_stream_current(input)
            }
        }
    }

    fn decide_key(&mut self, decision: &KeyDecision, consumed: bool) {
        // A key pressed before a session protection boundary never reaches a
        // client after it: the curtain released every key the seat held.
        self.wayland.refresh_keyboard_delivery();
        if decision.delivery.is_some() && decision.delivery != self.wayland.delivery_route() {
            if matches!(
                decision.source,
                crate::desktop_protocol::KeyInputSource::Physical
            ) {
                if decision.state == KeyState::Pressed {
                    self.wayland
                        .intercepted_keys
                        .entry(decision.keycode)
                        .or_insert(true);
                }
                self.note_key_withheld(decision.keycode, decision.state);
            }
            return;
        }
        if decision.epoch != self.desktop_work.key_epoch {
            if matches!(
                decision.source,
                crate::desktop_protocol::KeyInputSource::Physical
            ) {
                self.note_key_withheld(decision.keycode, decision.state);
            }
            return;
        }
        if !self.key_decision_source_current(decision) {
            return;
        }
        if !matches!(
            decision.source,
            crate::desktop_protocol::KeyInputSource::Physical
        ) {
            if decision.state == KeyState::Released || !consumed {
                self.forward_key(decision);
            }
            return;
        }
        if decision.state == KeyState::Released {
            // Eligibility belongs to the accepted Down, not to what the
            // generation makes of this Up. Retire only this physical source;
            // the eligible union suppresses an unmatched or still-shared Up.
            self.wayland.intercepted_keys.remove(&decision.keycode);
            self.forward_key(decision);
            return;
        }
        if consumed || decision.control_paused {
            self.wayland
                .intercepted_keys
                .insert(decision.keycode, decision.control_paused);
            self.note_key_withheld(decision.keycode, decision.state);
        } else if decision
            .delivery
            .is_some_and(|route| route.request.is_some())
        {
            self.forward_key(decision);
        } else if self.wayland.keep_key_for_launch(
            decision.keycode,
            decision.state,
            decision.time,
            decision.modifiers_before,
            decision.modifiers,
        ) {
            // Only check held-for-launch keys when unconsumed by the desktop: shortcuts during
            // launch remain shortcuts, and desktop-consumed keys never belong to the launching app.
            self.note_key_withheld(decision.keycode, decision.state);
        } else {
            if decision.remote.is_none()
                && decision.state == KeyState::Pressed
                && !decision.modifier_key
            {
                if let Some(evdev_code) = decision.keycode.raw().checked_sub(8) {
                    self.accept_key(evdev_code, decision.press_serial);
                }
            }
            if decision.remote.is_none()
                && decision.state == KeyState::Pressed
                && decision.keycode.raw().checked_sub(8) == Some(1)
                && self.cancel_active_drag()
            {
                // Keep the accepted Escape's release with its consumed press.
                // Cancelling the drag never releases a physical pointer button.
                self.wayland
                    .intercepted_keys
                    .insert(decision.keycode, false);
                self.note_key_withheld(decision.keycode, decision.state);
                return;
            }
            if self.wayland.keep_key_for_launch(
                decision.keycode,
                decision.state,
                decision.time,
                decision.modifiers_before,
                decision.modifiers,
            ) {
                self.note_key_withheld(decision.keycode, decision.state);
            } else {
                self.forward_key(decision);
            }
        }
    }

    /// Hands one key to the focused client, under the modifiers the keymap
    /// holds now — which are the ones this key left, because no later key
    /// has been through the keymap yet.
    fn forward_key(&mut self, decision: &KeyDecision) {
        match decision.source {
            crate::desktop_protocol::KeyInputSource::Virtual {
                source,
                origin,
                target,
            } => {
                if self.virtual_key_source_current(source, origin, target) {
                    self.forward_virtual_native(
                        source,
                        target,
                        decision.keycode,
                        decision.state,
                        decision.mods_changed,
                    );
                }
                return;
            }
            crate::desktop_protocol::KeyInputSource::Remote { input } => {
                if self.input_stream_current(input) {
                    let _ = self.forward_eligible_key(
                        hardware_routing::NativeKeySource::Remote(input),
                        decision.keycode,
                        decision.state,
                        decision.time,
                        decision.mods_changed,
                        None,
                    );
                }
                return;
            }
            crate::desktop_protocol::KeyInputSource::Physical => {}
        }
        let local = self.wayland.input_method.local.is_some();
        let grabbed = self
            .wayland
            .seat
            .input_method()
            .owns_keyboard_grab(&self.wayland.keyboard);
        if decision.state == KeyState::Released
            && self
                .wayland
                .input_method
                .routed_keys
                .remove(&decision.keycode)
            && (!local || !grabbed)
        {
            // Its press went only to the local engine. Retire its eligible
            // ownership without releasing into the retained application.
            if self.input_routing.forget_native_key(
                hardware_routing::NativeKeySource::Physical,
                decision.keycode,
            ) {
                self.wayland.keyboard.forget_forwarded_key(decision.keycode);
                self.wayland
                    .note_delivery_key(decision.keycode, KeyState::Released);
            }
            self.wayland
                .abandon_held_user_intents(PhysicalGesture::Key(decision.keycode.raw()));
            self.forward_native_modifiers(decision.mods_changed);
            return;
        }
        if local {
            if !grabbed {
                return;
            }
            if decision.state == KeyState::Pressed {
                self.wayland
                    .input_method
                    .routed_keys
                    .insert(decision.keycode);
            }
        }
        let gesture = PhysicalGesture::Key(decision.keycode.raw());
        let Some((serial, focused_target)) = self.forward_eligible_key(
            hardware_routing::NativeKeySource::Physical,
            decision.keycode,
            decision.state,
            decision.time,
            decision.mods_changed,
            Some(decision.modifiers_before),
        ) else {
            if decision.state == KeyState::Released {
                self.wayland.abandon_held_user_intents(gesture);
            }
            return;
        };
        match (decision.state, focused_target) {
            (KeyState::Pressed, Some(target)) => {
                if !decision.modifier_key {
                    note_input_delivered(target.surface(), InputKind::Discrete);
                }
                if decision.remote.is_none() {
                    self.wayland.remember_physical_user_intent(
                        serial,
                        target.surface().clone(),
                        Some(gesture),
                    );
                }
            }
            // The keyboard's focus is where a key is released, so a release
            // delivered to the press's surface is a release on it.
            (KeyState::Released, Some(target)) => {
                self.wayland
                    .end_physical_user_intent(gesture, None, target.surface(), true);
            }
            (_, None) => self.wayland.abandon_held_user_intents(gesture),
        }
    }

    /// A key that reached no client is no press of any surface's, and its
    /// release must not end an older one.
    fn note_key_withheld(&mut self, keycode: Keycode, _state: KeyState) {
        self.wayland
            .abandon_held_user_intents(PhysicalGesture::Key(keycode.raw()));
    }

    pub(super) fn execute_broker_keyboard_action(&mut self, action: Option<KeyboardAction>) {
        match action {
            Some(KeyboardAction::RevokeKeyboardLease) => {
                self.wayland.stop_keyboard_delivery(true, true)
            }
            Some(KeyboardAction::DisableEffect) => {
                self.effects_disabled = true;
                for device in self.devices.values_mut() {
                    for surface in device.surfaces.values_mut() {
                        surface.flip.damaged();
                    }
                }
                performance::recorder().record_keyed(KeyedGroup::Output, "effect_escape", 1, 0, 0);
            }
            Some(KeyboardAction::ArmReload) => {
                self.arm_generation_reload(GenerationTarget::Canonical, None);
            }
            Some(KeyboardAction::SwitchVt(vt)) => {
                info!(event = "vt_switch_requested", to = vt);
                let attempt = self
                    .render_submission
                    .begin_vt_switch(vt, VT_SWITCH_VERIFICATION.now());
                #[cfg(feature = "fault-injection")]
                let accept_without_switch = self.application_session.injected_fault().as_deref()
                    == Some("accept-vt-switch-without-switch");
                #[cfg(not(feature = "fault-injection"))]
                let accept_without_switch = false;
                let change_error = if accept_without_switch {
                    info!(event = "vt_switch_acceptance_injected", to = vt);
                    None
                } else {
                    self.session.change_vt(vt).err()
                };
                if let Some(error) = change_error {
                    self.render_submission
                        .restore_after_failed_vt_switch(attempt);
                    error!(event = "vt_switch_failed", to = vt, %error);
                } else {
                    if let Some(epoch) = self.render_submission.verification_epoch(attempt) {
                        info!(
                            event = "vt_switch_render_quiesced",
                            to = vt,
                            epoch,
                            "waiting for libseat to finish pausing DRM and input"
                        );
                        self.schedule_vt_switch_verification(epoch);
                    }
                    #[cfg(feature = "fault-injection")]
                    if vt != compositor_vt() {
                        self.inject_vt_release_render_permission_fault();
                    }
                }
            }
            None => {}
        }
    }

    fn schedule_vt_switch_verification(&mut self, epoch: u64) {
        let result = self.loop_handle.insert_source(
            Timer::from_duration(VT_SWITCH_VERIFICATION_TIMEOUT),
            move |_, _, runtime| {
                runtime.verify_vt_switch(epoch);
                TimeoutAction::Drop
            },
        );
        if let Err(error) = result {
            error!(
                event = "vt_switch_verification_timer_failed",
                epoch,
                %error,
                "retaining a fail-closed render block because the switch cannot be verified later"
            );
            self.render_submission.mark_kernel_state_unknown();
        }
    }

    fn verify_vt_switch(&mut self, epoch: u64) {
        match self
            .render_submission
            .verify_switch(epoch, kernel_active_vt())
        {
            VtSwitchVerification::Stale => {
                debug!(event = "vt_switch_verification_stale", epoch);
            }
            VtSwitchVerification::Released { observed_vt } => {
                info!(event = "vt_switch_release_verified", epoch, observed_vt);
            }
            VtSwitchVerification::Resume => {
                info!(
                    event = "vt_switch_quiescence_cancelled",
                    epoch, "the accepted switch did not move the kernel away from VT9"
                );
                self.redraw_all();
            }
            VtSwitchVerification::Unverified => {
                warn!(
                    event = "vt_switch_quiescence_unverified",
                    epoch,
                    "the active VT could not be read; retaining a fail-closed render block until a verified session activation"
                );
            }
        }
    }

    #[cfg(feature = "fault-injection")]
    fn inject_vt_release_render_permission_fault(&mut self) {
        if self.application_session.injected_fault().as_deref()
            != Some("render-permission-denied-during-vt-release")
        {
            return;
        }
        let target = self
            .devices
            .iter()
            .find_map(|(node, device)| device.surfaces.keys().next().map(|crtc| (*node, *crtc)));
        let Some((node, crtc)) = target else {
            error!(
                event = "vt_release_render_permission_fault_failed",
                "no DRM output was available for fault injection"
            );
            self.running.store(false, Ordering::SeqCst);
            return;
        };
        let error = anyhow::Error::new(io::Error::from(io::ErrorKind::PermissionDenied))
            .context("injected DRM queue access loss");
        if self.recover_vt_release_render_error(node, crtc, &error) {
            info!(event = "vt_release_render_permission_fault_injected");
        } else {
            error!(
                event = "vt_release_render_permission_fault_failed",
                "the injected access loss was not accepted during a proven release"
            );
            self.running.store(false, Ordering::SeqCst);
        }
    }
}

/// The time mouse keys' input is stamped with: milliseconds for the seat,
/// and microseconds for relative motion, from the behaviour clock.
pub(super) fn keypad_time() -> (u32, u64) {
    let now = crate::clock::behaviour_monotonic();
    (
        u32::try_from(now.as_millis() & u128::from(u32::MAX)).unwrap_or_default(),
        u64::try_from(now.as_micros()).unwrap_or(u64::MAX),
    )
}

/// A momentary modifier role from the seat's actual keymap. Lock keys already
/// retain their own state; LevelThree retains ordinary AltGr character intent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StickyModifier {
    Shift,
    Ctrl,
    Alt,
    Logo,
    LevelThree,
}

impl StickyModifier {
    fn of(symbol: smithay::input::keyboard::Keysym) -> Option<Self> {
        use smithay::input::keyboard::keysyms;
        match symbol.raw() {
            keysyms::KEY_Shift_L | keysyms::KEY_Shift_R => Some(Self::Shift),
            keysyms::KEY_Control_L | keysyms::KEY_Control_R => Some(Self::Ctrl),
            keysyms::KEY_Alt_L | keysyms::KEY_Alt_R => Some(Self::Alt),
            keysyms::KEY_Super_L | keysyms::KEY_Super_R => Some(Self::Logo),
            keysyms::KEY_ISO_Level3_Shift => Some(Self::LevelThree),
            _ => None,
        }
    }

    fn held_in(self, mask: &mut StickyMask) -> &mut bool {
        match self {
            Self::Shift => &mut mask.shift,
            Self::Ctrl => &mut mask.ctrl,
            Self::Alt => &mut mask.alt,
            Self::Logo => &mut mask.logo,
            Self::LevelThree => &mut mask.level_three,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct StickyMask {
    shift: bool,
    ctrl: bool,
    alt: bool,
    logo: bool,
    level_three: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct StickyModifiers {
    /// A modifier pressed with no other key held and none pressed since.
    armed: Option<Keycode>,
    held: StickyMask,
    context: Option<StickyContext>,
    /// Never reset when a preference, focus or map retires the current input.
    next_serial: u64,
    latch_revision: u64,
    consumed_by: Option<u64>,
    strokes: BTreeMap<Keycode, StickyStroke>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StickyStroke {
    serial: u64,
    context: StickyContext,
    delivery: Option<wayland_keyboard_delivery::DeliveryRoute>,
    latch_revision: u64,
    modifiers: ModifiersState,
    activation: Option<ResponseActivationEvidence>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StickyContext {
    protection: u64,
    keyboard: u64,
    group: u32,
    focus: Option<u64>,
    local_only: bool,
}

impl Runtime {
    fn sticky_context(&self) -> StickyContext {
        StickyContext {
            protection: self.desktop_work.key_epoch,
            keyboard: self.wayland.desktop_keyboard.epoch,
            group: self.wayland.desktop_keyboard.group,
            focus: self.wayland.focused_window,
            local_only: self.wayland.input_access.local_only,
        }
    }

    /// A latch belongs to the input context that admitted it. Replacing a map,
    /// removing a device, changing focus or crossing protection retires it.
    fn settle_sticky_context(&mut self) {
        let context = self.sticky_context();
        if self.wayland.sticky_modifiers.context != Some(context) {
            self.wayland.sticky_modifiers.context = Some(context);
            self.wayland.sticky_modifiers.armed = None;
            self.wayland.sticky_modifiers.strokes.clear();
            self.wayland.sticky_modifiers.consumed_by = None;
            if self.wayland.sticky_modifiers.held != StickyMask::default() {
                self.hold_sticky_modifiers(StickyMask::default());
            }
        }
    }

    fn sticky_modifier(&mut self, keycode: Keycode) -> Option<StickyModifier> {
        let keyboard = self.wayland.keyboard.clone();
        keyboard.with_xkb_state(&mut self.wayland, |context| {
            let xkb = context.xkb().lock().unwrap();
            // The state reference stays under the XKB guard and never escapes.
            StickyModifier::of(unsafe { xkb.state() }.key_get_one_sym(keycode))
        })
    }

    pub(super) fn adopt_input_access(&mut self, access: crate::desktop_protocol::InputAccess) {
        if access.local_only {
            self.stop_all_input_streams();
        }
        let sticky_ended = self.wayland.input_access.sticky_keys && !access.sticky_keys;
        self.wayland.input_access = access;
        self.settle_sticky_context();
        if sticky_ended {
            self.wayland.sticky_modifiers.armed = None;
            self.hold_sticky_modifiers(StickyMask::default());
        }
    }

    /// Pre-keymap sticky-keys update: arms solo modifiers, disarms on other keys, and releases
    /// latches only on an accepted consumer's release; assigns every local press an identity even
    /// when Sticky Keys is off.
    fn sticky_keys_before(
        &mut self,
        keycode: Keycode,
        state: KeyState,
        delivery: Option<wayland_keyboard_delivery::DeliveryRoute>,
        native_transition: bool,
    ) -> u64 {
        self.settle_sticky_context();
        let press_serial = match state {
            KeyState::Pressed => {
                let modifiers = self.wayland.keyboard.modifier_state();
                let context = self.sticky_context();
                let sticky = &mut self.wayland.sticky_modifiers;
                sticky.next_serial = sticky.next_serial.wrapping_add(1).max(1);
                let serial = sticky.next_serial;
                sticky.strokes.insert(
                    keycode,
                    StickyStroke {
                        serial,
                        context,
                        delivery,
                        latch_revision: sticky.latch_revision,
                        modifiers,
                        activation: None,
                    },
                );
                serial
            }
            KeyState::Released => self
                .wayland
                .sticky_modifiers
                .strokes
                .remove(&keycode)
                .map_or(0, |stroke| stroke.serial),
        };
        if !self.wayland.input_access.sticky_keys {
            return press_serial;
        }
        match (state, self.sticky_modifier(keycode)) {
            (KeyState::Pressed, Some(_)) if native_transition => {
                let chord = self
                    .wayland
                    .keyboard
                    .pressed_keys()
                    .iter()
                    .any(|held| *held != keycode);
                self.wayland.sticky_modifiers.armed = (!chord).then_some(keycode);
            }
            (KeyState::Pressed, _) => self.wayland.sticky_modifiers.armed = None,
            (KeyState::Released, None) => {
                if press_serial != 0
                    && self.wayland.sticky_modifiers.consumed_by == Some(press_serial)
                {
                    self.hold_sticky_modifiers(StickyMask::default());
                }
            }
            (KeyState::Released, Some(_)) => {}
        }
        press_serial
    }

    /// Revalidate the exact still-held local stroke and its effective context.
    /// Delayed work cannot borrow a later same-code hold, a newer latch or a
    /// replacement delivery route on the same focused window.
    pub(super) fn accepted_keycode(
        &mut self,
        evdev_code: u32,
        press_serial: u64,
    ) -> Option<Keycode> {
        self.wayland.refresh_keyboard_delivery();
        self.settle_sticky_context();
        if press_serial == 0 {
            return None;
        }
        let keycode = Keycode::new(evdev_code.checked_add(8)?);
        let stroke = self.wayland.sticky_modifiers.strokes.get(&keycode)?;
        (stroke.serial == press_serial
            && stroke.context == self.sticky_context()
            && stroke.delivery == self.wayland.delivery_route()
            && stroke.latch_revision == self.wayland.sticky_modifiers.latch_revision
            && stroke.modifiers == self.wayland.keyboard.modifier_state()
            && self.wayland.keyboard.pressed_keys().contains(&keycode))
        .then_some(keycode)
    }

    pub(super) fn take_key_activation_evidence(
        &mut self,
        evdev_code: u32,
        press_serial: u64,
    ) -> Option<ResponseActivationEvidence> {
        let keycode = self.accepted_keycode(evdev_code, press_serial)?;
        self.wayland
            .sticky_modifiers
            .strokes
            .get_mut(&keycode)?
            .activation
            .take()
    }

    pub(super) fn accept_key(&mut self, evdev_code: u32, press_serial: u64) {
        if !self.wayland.input_access.sticky_keys {
            return;
        }
        let Some(keycode) = self.accepted_keycode(evdev_code, press_serial) else {
            return;
        };
        if self.sticky_modifier(keycode).is_none()
            && self.wayland.sticky_modifiers.held != StickyMask::default()
            && self.wayland.sticky_modifiers.consumed_by.is_none()
        {
            self.wayland.sticky_modifiers.consumed_by = Some(press_serial);
        }
    }

    #[cfg(test)]
    pub(super) fn test_key_press_serial(&self, evdev_code: u32) -> Option<u64> {
        let keycode = Keycode::new(evdev_code.checked_add(8)?);
        self.wayland
            .sticky_modifiers
            .strokes
            .get(&keycode)
            .map(|stroke| stroke.serial)
    }

    /// Sticky keys, once a key has been through the keymap: a modifier let go
    /// with nothing else pressed since becomes sticky, or stops being sticky
    /// if it already was.
    fn sticky_keys_after(&mut self, keycode: Keycode, state: KeyState) {
        if !self.wayland.input_access.sticky_keys
            || state != KeyState::Released
            || self.wayland.sticky_modifiers.armed != Some(keycode)
        {
            return;
        }
        self.wayland.sticky_modifiers.armed = None;
        let Some(modifier) = self.sticky_modifier(keycode) else {
            return;
        };
        let mut held = self.wayland.sticky_modifiers.held;
        let slot = modifier.held_in(&mut held);
        *slot = !*slot;
        self.hold_sticky_modifiers(held);
    }

    fn hold_sticky_modifiers(&mut self, held: StickyMask) {
        if self.wayland.sticky_modifiers.held != held {
            self.wayland.sticky_modifiers.latch_revision =
                self.wayland.sticky_modifiers.latch_revision.wrapping_add(1);
            self.wayland.sticky_modifiers.consumed_by = None;
        }
        self.wayland.sticky_modifiers.held = held;
        let processed_keys = self.wayland.keyboard.pressed_keys();
        let mut physical = StickyMask::default();
        for key in processed_keys {
            if let Some(modifier) = self.sticky_modifier(key) {
                *modifier.held_in(&mut physical) = true;
            }
        }
        let keyboard = self.wayland.keyboard.clone();
        let mut modifiers = keyboard.modifier_state();
        modifiers.shift = held.shift || physical.shift;
        modifiers.ctrl = held.ctrl || physical.ctrl;
        modifiers.alt = held.alt || physical.alt;
        modifiers.logo = held.logo || physical.logo;
        modifiers.iso_level3_shift = held.level_three || physical.level_three;
        keyboard.set_modifier_state(modifiers);
        if let Some(focus) = keyboard.current_focus() {
            self.wayland.deliver_keyboard_modifiers(
                focus.surface(),
                keyboard.modifier_state(),
                SERIAL_COUNTER.next_serial(),
            );
        }
    }

    /// Whether mouse keys may move or press the pointer now: they are on, and
    /// a key of the keypad whose press the desktop kept is still down.
    fn keypad_key_kept(&self) -> bool {
        self.wayland.input_access.mouse_keys
            && self
                .wayland
                .intercepted_keys
                .iter()
                .any(|(keycode, owned)| {
                    !owned
                        && keycode.raw().checked_sub(8).is_some_and(|code| {
                            crate::desktop_protocol::KEYPAD_EVDEV_CODES.contains(&code)
                        })
                })
    }

    pub(super) fn move_pointer_by_keys(&mut self, dx: f64, dy: f64) {
        let step = crate::desktop_protocol::MAX_KEYPAD_POINTER_STEP;
        if !self.keypad_key_kept()
            || !dx.is_finite()
            || !dy.is_finite()
            || dx.abs() > step
            || dy.abs() > step
        {
            debug!(event = "keypad_pointer_motion_dropped", dx, dy);
            return;
        }
        let moved = self.wayland.physical_pointer.move_by(dx, dy);
        let (time, micros) = keypad_time();
        self.synthetic_input.push_back(InputMessage::PointerMoved {
            moved,
            relative: Some(crate::input_thread::RelativePointerMotion {
                dx,
                dy,
                dx_unaccelerated: dx,
                dy_unaccelerated: dy,
                micros,
            }),
            time,
        });
    }

    pub(super) fn pointer_button_by_keys(
        &mut self,
        button: u32,
        pressed: bool,
        key_press: Option<u64>,
    ) {
        let allowed = matches!(button, 272..=274)
            && if pressed {
                self.keypad_key_kept() && !self.keypad_buttons.contains(&button)
            } else {
                self.keypad_buttons.contains(&button)
            };
        if !allowed {
            debug!(event = "keypad_pointer_button_dropped", button, pressed);
            return;
        }
        if pressed {
            self.keypad_buttons.push(button);
            self.keypad_press_sequence = self.keypad_press_sequence.saturating_sub(1);
        } else {
            self.keypad_buttons.retain(|held| *held != button);
        }
        let (time, micros) = keypad_time();
        self.synthetic_input.push_back(InputMessage::PointerButton {
            origin: crate::desktop_protocol::PointerButtonOrigin::MouseKeys {
                key_press: key_press.filter(|_| pressed),
            },
            position: self.wayland.physical_pointer.position(),
            button,
            state: if pressed {
                ButtonState::Pressed
            } else {
                ButtonState::Released
            },
            time,
            // Distinct epoch prevents keypad clicks from pairing with physical clicks as
            // double-clicks.
            source_time: crate::desktop_protocol::InputTime {
                epoch: u64::MAX,
                micros,
            },
            press_sequence: self.keypad_press_sequence,
        });
    }

    pub(super) fn deliver_held_key(&mut self, evdev_code: u32, press_serial: u64) {
        let Some(keycode) = self.accepted_keycode(evdev_code, press_serial) else {
            return;
        };
        let Some(delivery) = self
            .wayland
            .sticky_modifiers
            .strokes
            .get(&keycode)
            .map(|stroke| stroke.delivery)
        else {
            return;
        };
        let held = self
            .pressed_keys
            .values()
            .any(|pressed| pressed.contains(&keycode));
        // A key the desktop consumed is kept under `false`; the broker's own
        // keys and a window under control are kept under `true`.
        if !self.wayland.input_access.slow_keys
            || !held
            || self.wayland.intercepted_keys.get(&keycode) != Some(&false)
        {
            debug!(event = "held_key_delivery_dropped", evdev_code);
            return;
        }
        self.accept_key(evdev_code, press_serial);
        if evdev_code == 1 && self.cancel_active_drag() {
            // The exact physically held stroke passed Slow Keys and all
            // serial/context fences above; rejected or stale strokes cannot
            // reach this cancellation.
            return;
        }
        self.wayland.intercepted_keys.remove(&keycode);
        let modifiers = self.wayland.keyboard.modifier_state();
        let time =
            u32::try_from(self.wayland.desktop_keyboard.timestamp_millis & u64::from(u32::MAX))
                .unwrap_or_default();
        self.forward_key(&KeyDecision {
            source: crate::desktop_protocol::KeyInputSource::Physical,
            delivery,
            remote: None,
            keycode,
            press_serial,
            press_sequence: 0,
            state: KeyState::Pressed,
            time,
            mods_changed: false,
            modifiers_before: modifiers,
            modifiers,
            control_paused: false,
            modifier_key: false,
            epoch: self.desktop_work.key_epoch,
            decides: true,
        });
    }
}

#[cfg(test)]
mod preference_key_tests {
    use super::*;
    use crate::desktop_protocol::PersistentWriteId;

    #[test]
    fn both_changed_and_unchanged_key_answers_retain_one_actual_write_identity() {
        let directory = tempfile::tempdir().unwrap();
        for changed in [false, true] {
            let before = keyed_desktop();
            let mut answered = before.clone();
            if changed {
                answered.persistent_state = serde_json::json!({"key_choice":"new"});
            }
            let expected = answered.persistent_state.clone();
            let request = PersistentWriteId::allocate();
            let action = DesktopAction::SavePersistentState {
                request: Some(request),
            };
            let mut outcome = PendingKeyOutcome::of(&before, answered, action).unwrap();
            assert_eq!(outcome.state.is_some(), changed);
            let mut store = DesktopStore {
                path: directory.path().join(format!("key-{changed}.json")),
                contents: DesktopStoreContents {
                    schema: DESKTOP_STORE_SCHEMA,
                    generation: before.persistent_state,
                    ..DesktopStoreContents::default()
                },
                writer: std::sync::OnceLock::new(),
                load: DesktopStoreLoad::Missing,
                touched_displays: Default::default(),
                load_notice_pending: false,
                pending_read: None,
                pending_recovery: None,
                recovery_notice_base: None,
            };
            outcome.preferences.reserve(&store).unwrap();
            outcome.preferences.adopted(&store, true);
            if let Some(state) = outcome.state {
                store.contents.generation = state.persistent_state;
                outcome
                    .preferences
                    .save(&store, PreferenceWriteTrigger::Changed, true)
                    .unwrap();
            }
            let DesktopAction::SavePersistentState { request: retained } = outcome.action else {
                panic!("the key's save action was lost");
            };
            outcome
                .preferences
                .save(&store, PreferenceWriteTrigger::Explicit(retained), true)
                .unwrap();
            store.save().unwrap();
            assert_eq!(
                store.saved(),
                vec![DesktopStoreResult {
                    request: Some(request),
                    state: expected,
                    error: None,
                }]
            );
        }
    }

    #[test]
    fn duplicate_key_save_tags_are_rejected_before_a_pending_state_can_be_adopted() {
        let before = keyed_desktop();
        let mut answered = before.clone();
        answered.persistent_state = serde_json::json!({"unadopted":true});
        let request = PersistentWriteId::allocate();
        let action = DesktopAction::SavePersistentState {
            request: Some(request),
        };
        let result = PendingKeyOutcome::of(
            &before,
            answered,
            DesktopAction::Batch {
                actions: vec![action.clone(), action],
            },
        );
        assert!(result.is_err());
    }
}
