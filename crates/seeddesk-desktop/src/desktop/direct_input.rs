//! Captured direct-device policy for the generation's ordinary controls.
//! Native clients retain their own touch/tablet streams; this never injects
//! pointer events or creates physical user-intent authority.
use super::*;
use seeddesk_core::desktop_protocol::{
    DesktopTabletChange, DesktopTabletEvent, DirectInputSource, ShellInputTarget, ShellTouchChange,
    ShellTouchEvent, VirtualKeyOrigin,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum DirectHold {
    Touch,
    Tip,
    Button(u32),
}
impl DirectHold {
    fn button(self) -> u32 {
        match self {
            Self::Touch | Self::Tip => PRIMARY_POINTER_BUTTON,
            Self::Button(button) => button,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct ControlCapture {
    source: DirectInputSource,
    target: ShellInputTarget,
    latest: InputTime,
    position: Point,
    owner: InteractionOwner,
    window: Option<u64>,
}
#[derive(Default)]
struct DirectInputModel {
    capture: Option<ControlCapture>,
    holds: BTreeSet<DirectHold>,
    mouse_buttons: BTreeSet<u32>,
    pointer_owner: Option<VirtualKeyOrigin>,
    pointer_buttons: BTreeSet<u32>,
    pen_positions: BTreeMap<(u64, u64), (InputTime, Point)>,
    client_contacts: VecDeque<(DirectInputSource, InputTime)>,
}
thread_local! {
    static DIRECT_INPUT: RefCell<DirectInputModel> = RefCell::new(DirectInputModel::default());
}

pub(super) fn direct_input_has_owner() -> bool {
    DIRECT_INPUT.with(|input| input.borrow().capture.is_some())
}
pub(super) fn direct_control_position(state: &DesktopState) -> Point {
    DIRECT_INPUT.with(|input| {
        input
            .borrow()
            .capture
            .map_or(state.pointer, |capture| capture.position)
    })
}
pub(super) fn reset_direct_input() {
    DIRECT_INPUT.with(|input| *input.borrow_mut() = DirectInputModel::default());
}
pub(super) fn cancel_direct_input(state: &mut DesktopState) {
    if DIRECT_INPUT.with(|input| {
        let mut input = input.borrow_mut();
        input.holds.clear();
        input.capture.take().is_some()
    }) {
        retire_pointer_input(state);
    }
}
/// Device lifetime news also arrives after all contacts have ended. Retire
/// closed focus receipts and pen positions without touching mouse coholds.
pub(super) fn direct_input_device_removed(state: &mut DesktopState, device: u64) {
    let owned = |source| match source {
        DirectInputSource::Touch { device: owner, .. }
        | DirectInputSource::Tablet { device: owner, .. } => owner == device,
    };
    let captured = DIRECT_INPUT.with(|input| {
        let mut input = input.borrow_mut();
        input.pen_positions.retain(|(owner, _), _| *owner != device);
        input.client_contacts.retain(|(source, _)| !owned(*source));
        input.capture.is_some_and(|capture| owned(capture.source))
    });
    if captured {
        cancel_direct_input(state);
    }
}

pub(super) fn direct_mouse_button(
    state: &mut DesktopState,
    button: u32,
    direction: DesktopPointerButtonState,
) {
    if direction == DesktopPointerButtonState::Pressed {
        cancel_direct_input(state);
        DIRECT_INPUT.with(|input| input.borrow_mut().mouse_buttons.insert(button));
    } else {
        DIRECT_INPUT.with(|input| input.borrow_mut().mouse_buttons.remove(&button));
    }
}
/// Ordinary controls have one pointer capture. OSK contacts are independently
/// owned in the keyboard model and never enter this capture.
pub(super) fn pointer_source_admitted(origin: VirtualKeyOrigin) -> bool {
    DIRECT_INPUT.with(|input| {
        let input = input.borrow();
        input.pointer_owner.is_none_or(|owner| owner == origin)
            && (origin == VirtualKeyOrigin::Local || input.capture.is_none())
    })
}
pub(super) fn pointer_source_button(
    state: &mut DesktopState,
    origin: VirtualKeyOrigin,
    button: u32,
    direction: DesktopPointerButtonState,
) -> bool {
    if !pointer_source_admitted(origin) {
        return false;
    }
    let accepted = DIRECT_INPUT.with(|input| {
        let mut input = input.borrow_mut();
        match direction {
            DesktopPointerButtonState::Pressed => {
                input.pointer_owner = Some(origin);
                input.pointer_buttons.insert(button);
                true
            }
            DesktopPointerButtonState::Released => {
                let owned =
                    input.pointer_owner == Some(origin) && input.pointer_buttons.remove(&button);
                if input.pointer_buttons.is_empty() {
                    input.pointer_owner = None;
                }
                owned
            }
        }
    });
    if accepted && origin == VirtualKeyOrigin::Local {
        direct_mouse_button(state, button, direction);
    }
    accepted
}
pub(super) fn pointer_input_stream_ended(state: &mut DesktopState, input: u64) {
    let owned = DIRECT_INPUT.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        if runtime.pointer_owner != Some(VirtualKeyOrigin::Remote { input }) {
            return false;
        }
        runtime.pointer_owner = None;
        runtime.pointer_buttons.clear();
        true
    });
    if owned {
        retire_pointer_input(state);
    }
}

pub(super) fn settle_direct_input(state: &mut DesktopState) {
    let capture = DIRECT_INPUT.with(|input| input.borrow().capture);
    if capture.is_some_and(|capture| {
        at(state, capture.position, |state| {
            InteractionRoute::of(state).pointer()
        }) != capture.owner
            || capture
                .window
                .is_some_and(|window| !window_is_shown(state, window))
    }) {
        cancel_direct_input(state);
    }
}
fn source_valid(source: DirectInputSource) -> bool {
    source.validate().is_ok()
}

fn target_window_at(state: &DesktopState, position: Point) -> Option<u64> {
    state
        .windows
        .iter()
        .rev()
        .find(|window| {
            window.mapped && window.presentation.shown && window.rectangle.contains(position)
        })
        .map(|window| window.id)
}
fn control_down(
    state: &mut DesktopState,
    source: DirectInputSource,
    target: ShellInputTarget,
    time: InputTime,
    position: Point,
    hold: DirectHold,
    physical: bool,
) -> DesktopAction {
    settle_direct_input(state);
    if !source_valid(source)
        || time.epoch == 0
        || target.validate().is_err()
        || !position.x.is_finite()
        || !position.y.is_finite()
        || seeddesk_ui::appearance::settling()
    {
        return DesktopAction::None;
    }
    // A contact on the desktop's own controls lands on no window, so it opens
    // no file dialog. One no device made replaces no press of the person's.
    if physical {
        note_physical_contact(state);
    }
    let continued = DIRECT_INPUT.with(|input| {
        let mut input = input.borrow_mut();
        let capture = input.capture?;
        if capture.source != source
            || capture.target != target
            || time.elapsed_since(capture.latest).is_none()
        {
            return Some(false);
        }
        if input.holds.contains(&hold) {
            return Some(false);
        }
        let deliver = !input
            .holds
            .iter()
            .any(|held| held.button() == hold.button());
        input.holds.insert(hold);
        if let Some(capture) = input.capture.as_mut() {
            capture.latest = time;
            capture.position = position;
        }
        Some(deliver)
    });
    if let Some(deliver) = continued {
        if !deliver {
            return DesktopAction::None;
        }
        note_pointer_source(time);
        return pointer_button_policy_at(
            state,
            position,
            hold.button(),
            DesktopPointerButtonState::Pressed,
            DIRECT_INPUT.with(|input| input.borrow().capture.and_then(|capture| capture.window)),
            false,
        );
    }
    let available = DIRECT_INPUT.with(|input| {
        let input = input.borrow();
        input.capture.is_none() && input.mouse_buttons.is_empty() && input.pointer_owner.is_none()
    });
    let generation = generation_state(state);
    if !available
        || generation.drag.is_some()
        || generation.pending_drag.is_some()
        || generation.resize.is_some()
        || generation.bar_drag.is_some()
    {
        return DesktopAction::None;
    }
    let owner = at(state, position, |state| {
        InteractionRoute::of(state).pointer()
    });
    let window = target_window_at(state, position);
    DIRECT_INPUT.with(|input| {
        let mut input = input.borrow_mut();
        input.holds.insert(hold);
        input.capture = Some(ControlCapture {
            source,
            target,
            latest: time,
            position,
            owner,
            window,
        })
    });
    note_pointer_source(time);
    pointer_button_policy_at(
        state,
        position,
        hold.button(),
        DesktopPointerButtonState::Pressed,
        window,
        false,
    )
}
fn update_capture(
    source: DirectInputSource,
    target: ShellInputTarget,
    time: InputTime,
    position: Option<Point>,
) -> Option<ControlCapture> {
    DIRECT_INPUT.with(|input| {
        let mut input = input.borrow_mut();
        let capture = input.capture.as_mut()?;
        if capture.source != source
            || capture.target != target
            || time.elapsed_since(capture.latest).is_none()
            || position.is_some_and(|position| !position.x.is_finite() || !position.y.is_finite())
        {
            return None;
        }
        capture.latest = time;
        if let Some(position) = position {
            capture.position = position;
        }
        let capture = *capture;
        Some(capture)
    })
}
fn control_motion(
    state: &mut DesktopState,
    source: DirectInputSource,
    target: ShellInputTarget,
    time: InputTime,
    position: Point,
) -> DesktopAction {
    settle_direct_input(state);
    let Some(capture) = update_capture(source, target, time, Some(position)) else {
        return DesktopAction::None;
    };
    if at(state, capture.position, |state| {
        InteractionRoute::of(state).pointer()
    }) != capture.owner
    {
        cancel_direct_input(state);
        return DesktopAction::None;
    }
    note_pointer_source(time);
    pointer_motion_policy_at(state, capture.position, false)
}
fn control_end(
    state: &mut DesktopState,
    source: DirectInputSource,
    target: ShellInputTarget,
    time: InputTime,
    cancelled: bool,
    hold: DirectHold,
) -> DesktopAction {
    settle_direct_input(state);
    let Some(capture) = update_capture(source, target, time, None) else {
        return DesktopAction::None;
    };
    if cancelled || seeddesk_ui::appearance::settling() {
        cancel_direct_input(state);
        return DesktopAction::None;
    }
    let release = DIRECT_INPUT.with(|input| {
        let mut input = input.borrow_mut();
        if !input.holds.remove(&hold) {
            return false;
        }
        let release = !input
            .holds
            .iter()
            .any(|held| held.button() == hold.button());
        if input.holds.is_empty() {
            input.capture = None;
        }
        release
    });
    if !release {
        return DesktopAction::None;
    }
    note_pointer_source(time);
    pointer_button_policy_at(
        state,
        capture.position,
        hold.button(),
        DesktopPointerButtonState::Released,
        capture.window,
        false,
    )
}

pub(super) fn direct_shell_touch(
    state: &mut DesktopState,
    input: ShellTouchEvent,
) -> DesktopAction {
    let source = |contact| DirectInputSource::Touch {
        device: input.device,
        contact,
    };
    match input.change {
        // The broker numbers every Down a device made, and only those.
        ShellTouchChange::Down { contact, position } => control_down(
            state,
            source(contact),
            input.target,
            input.time,
            position,
            DirectHold::Touch,
            input.press_sequence.is_some(),
        ),
        ShellTouchChange::Motion { contact, position } => {
            control_motion(state, source(contact), input.target, input.time, position)
        }
        ShellTouchChange::Up { contact } => control_end(
            state,
            source(contact),
            input.target,
            input.time,
            false,
            DirectHold::Touch,
        ),
        ShellTouchChange::Cancel { contact, .. } => control_end(
            state,
            source(contact),
            input.target,
            input.time,
            true,
            DirectHold::Touch,
        ),
        ShellTouchChange::Frame => DesktopAction::None,
    }
}
pub(super) fn direct_shell_tablet(
    state: &mut DesktopState,
    target: ShellInputTarget,
    input: DesktopTabletEvent,
) -> DesktopAction {
    let source = DirectInputSource::Tablet {
        device: input.device,
        tool: input.tool,
    };
    let id = (input.device, input.tool);
    match input.change {
        DesktopTabletChange::ProximityIn { axes } | DesktopTabletChange::Axes { axes } => {
            if let Some(position) = axes.position {
                DIRECT_INPUT.with(|held| {
                    let mut held = held.borrow_mut();
                    if (held.pen_positions.len()
                        < seeddesk_core::desktop_protocol::MAX_TABLET_TOOLS
                        || held.pen_positions.contains_key(&id))
                        && held.pen_positions.get(&id).is_none_or(|(time, _)| {
                            input.time.elapsed_since(*time).is_some()
                                || (matches!(input.change, DesktopTabletChange::ProximityIn { .. })
                                    && input.time.epoch > time.epoch)
                        })
                    {
                        held.pen_positions.insert(id, (input.time, position));
                    }
                });
                control_motion(state, source, target, input.time, position)
            } else {
                DesktopAction::None
            }
        }
        DesktopTabletChange::Tip { down: true } => {
            let position = DIRECT_INPUT.with(|held| held.borrow().pen_positions.get(&id).copied());
            position
                .filter(|(time, _)| input.time.elapsed_since(*time).is_some())
                .map_or(DesktopAction::None, |(_, position)| {
                    control_down(
                        state,
                        source,
                        target,
                        input.time,
                        position,
                        DirectHold::Tip,
                        input.press_sequence.is_some(),
                    )
                })
        }
        DesktopTabletChange::Tip { down: false } => {
            control_end(state, source, target, input.time, false, DirectHold::Tip)
        }
        DesktopTabletChange::Button {
            button,
            state: direction,
        } => {
            if direction == DesktopPointerButtonState::Released {
                control_end(
                    state,
                    source,
                    target,
                    input.time,
                    false,
                    DirectHold::Button(button),
                )
            } else {
                let position =
                    DIRECT_INPUT.with(|held| held.borrow().pen_positions.get(&id).copied());
                position
                    .filter(|(time, _)| input.time.elapsed_since(*time).is_some())
                    .map_or(DesktopAction::None, |(_, position)| {
                        control_down(
                            state,
                            source,
                            target,
                            input.time,
                            position,
                            DirectHold::Button(button),
                            input.press_sequence.is_some(),
                        )
                    })
            }
        }
        DesktopTabletChange::ProximityOut
        | DesktopTabletChange::Cancel { .. }
        | DesktopTabletChange::Removed => {
            DIRECT_INPUT.with(|held| held.borrow_mut().pen_positions.remove(&id));
            control_end(state, source, target, input.time, true, DirectHold::Tip)
        }
        _ => DesktopAction::None,
    }
}

/// Whether `source` already brought a client contact at `time` or later.
fn contact_already_seen(
    input: &DirectInputModel,
    source: DirectInputSource,
    time: InputTime,
) -> bool {
    input.client_contacts.iter().any(|(prior, at)| {
        *prior == source
            && (at.epoch > time.epoch || (at.epoch == time.epoch && at.micros >= time.micros))
    })
}

/// This fact is emitted only for a real native client Down. Focusing it never
/// replays the Down or changes its existing broker contact capture.
pub(super) fn direct_client_contact(
    state: &mut DesktopState,
    window: u64,
    client_connection: u64,
    source: DirectInputSource,
    time: InputTime,
) -> DesktopAction {
    if !source_valid(source) || time.epoch == 0 || client_connection == 0 {
        return DesktopAction::None;
    }
    let focuses = InteractionRoute::of(state).keyboard() == InteractionOwner::Shell
        && state.windows.iter().any(|entry| {
            entry.id == window
                && entry.client_connection == client_connection
                && entry.mapped
                && entry.presentation.shown
        });
    // Wherever the keyboard is, the person's touch or pen went to this
    // window: it is their last press, which may open a file dialog there.
    if !DIRECT_INPUT.with(|input| contact_already_seen(&input.borrow(), source, time)) {
        note_physical_client_contact(state, window, client_connection, focuses);
    }
    if !focuses {
        return DesktopAction::None;
    }
    let fresh = DIRECT_INPUT.with(|input| {
        let mut input = input.borrow_mut();
        if contact_already_seen(&input, source, time) {
            return false;
        }
        input.client_contacts.retain(|(prior, _)| *prior != source);
        input.client_contacts.push_back((source, time));
        if input.client_contacts.len() > 64 {
            input.client_contacts.pop_front();
        }
        true
    });
    if fresh {
        focus_and_raise(state, window);
    }
    DesktopAction::None
}

/// Supply coordinates to existing shell policy without changing the broker's
/// physical pointer fact in the returned state. This is a local policy view,
/// never a fabricated pointer event or a native seat operation.
fn at<T>(
    state: &mut DesktopState,
    position: Point,
    work: impl FnOnce(&mut DesktopState) -> T,
) -> T {
    let pointer = state.pointer;
    state.set_pointer(position);
    let result = work(state);
    state.set_pointer(pointer);
    result
}

pub(super) fn pointer_motion_policy_at(
    state: &mut DesktopState,
    position: Point,
    physical: bool,
) -> DesktopAction {
    let moved = position != state.pointer;
    at(state, position, |state| {
        let mut action = DesktopAction::None;
        if moved && InteractionRoute::of(state).pointer() == InteractionOwner::Shell && {
            let generation = generation_state(state);
            generation
                .desktop_menu
                .as_ref()
                .is_some_and(|menu| menu.selected.is_some())
                || generation
                    .bar_menu
                    .as_ref()
                    .is_some_and(|menu| menu.selected.is_some())
        } {
            update_generation_state(state, |generation| {
                if let Some(menu) = generation.desktop_menu.as_mut() {
                    menu.selected = None;
                }
                if let Some(menu) = generation.bar_menu.as_mut() {
                    menu.selected = None;
                }
            });
        }
        state.set_pointer(position);
        // While a text selection's press is held the shell holds still: the
        // motion is the selection's alone.
        if shown_text::motion(state) {
            return action;
        }
        apply_deferred_status_presence(state);
        synchronize_desktop_grid(state);
        synchronize_portal_indicators(state);
        synchronize_notification_center(state);
        synchronize_tray_menu(state);
        synchronize_bar_projections(state);
        synchronize_window_menu(state);
        synchronize_portal_cards(state);
        if matches!(
            InteractionRoute::of(state).pointer(),
            InteractionOwner::Lock
                | InteractionOwner::Authentication
                | InteractionOwner::DisplayConfirmation
        ) {
            // The trusted authentication curtain owns motion. It
            // changes only the prompt buttons' hover state and
            // which row of the open keyboard list is lit.
            note_lock_keyboard_pointer(state);
        } else if matches!(
            InteractionRoute::of(state).pointer(),
            InteractionOwner::PortalConsent
                | InteractionOwner::Print
                | InteractionOwner::ShortcutPrompt
        ) {
            // The consent curtain owns motion outright. Moving the
            // pointer only redraws its own hover state.
        } else if InteractionRoute::of(state).pointer() == InteractionOwner::ShutdownConfirmation
            && note_shutdown_pointer(state)
        {
            // A confirmation owns the whole pointer. A running
            // shutdown returns false here so application dialogs
            // continue receiving ordinary motion and hover.
        } else if InteractionRoute::of(state).pointer() == InteractionOwner::WidgetPicker {
            action = update_widget_picker_at_pointer(state);
        } else {
            if physical {
                set_cursor_growth(state, cursor_growth_for(note_pointer_motion(position)));
                note_autoscroll_pointer(state);
            }
            continue_pending_window_drag(state);
            continue_window_drag(state);
            continue_window_resize(state);
            continue_tile_drag(state);
            continue_scale_drag(state);
            continue_bar_button_drag(state);
            // Switcher panel stands over all other shell surfaces, and active search-field or
            // scrollbar-thumb drags keep pointer ownership until release even when dragged over
            // rows.
            if !note_switcher_pointer(state)
                && !continue_menu_search_drag(state)
                && !continue_bar_scroll_drag(state)
                && !continue_panel_scroll_drag(state)
                && !continue_row_scroll_drag(state)
                && !continue_menu_scroll_drag(state)
            {
                note_menu_pointer(state);
            }
        }
        action
    })
}

pub(super) fn pointer_button_policy_at(
    state: &mut DesktopState,
    position: Point,
    button: u32,
    button_state: DesktopPointerButtonState,
    target_window: Option<u64>,
    physical: bool,
) -> DesktopAction {
    at(state, position, |state| {
        let mut action = DesktopAction::None;
        // An active scroll gesture consumes the press that ends it and every release it began; a
        // release after zero travel hands that click back to its program.
        let pressed = button_state == DesktopPointerButtonState::Pressed;
        // A press on a window in flight catches it where it is drawn, and
        // lands on it there.
        let target_window = if pressed {
            super::window_physics::catch_flying_window(state, position).or(target_window)
        } else {
            target_window
        };
        if physical && pressed {
            note_desktop_keyboard_action();
            note_physical_pointer_press(state, button, target_window);
        }
        // A file dialog window that settles takes no press: no focus change,
        // no raise. Its release is swallowed with it.
        if question_window_press(state, position, button, button_state) {
            return DesktopAction::None;
        }
        // The shell's text selection takes a press with Alt on its text, the
        // release of a press it holds, and its Copy text menu's buttons.
        if let Some(answer) = shown_text::before_button(state, button, pressed, target_window) {
            return answer;
        }
        let menus_before = shell_menus_open(state);
        if button == PRIMARY_POINTER_BUTTON {
            window_metadata_button(pressed);
        }
        synchronize_desktop_grid(state);
        synchronize_portal_indicators(state);
        synchronize_notification_center(state);
        synchronize_tray_menu(state);
        synchronize_bar_projections(state);
        synchronize_window_menu(state);
        let dwell_panel_claims = dwell_controller_panel_at(state).is_some();
        if button == PRIMARY_POINTER_BUTTON && pressed && !dwell_panel_claims {
            hold_desktop_grid_press(state);
            hold_switcher_press(state);
            hold_notification_center_press(state);
        }
        let retained_portal_release = (button_state == DesktopPointerButtonState::Released
            && generation_state(state)
                .portal_pointer_buttons
                .contains(&button))
        .then(|| {
            handle_portal_pointer_button(state, button, button_state)
                .expect("the retained portal press owns its release")
        });
        let autoscroll_answer = if retained_portal_release.is_none()
            && generation_state(state).media_warnings.is_empty()
        {
            handle_autoscroll_button(state, button, pressed)
        } else {
            None
        };
        let autoscroll_took = autoscroll_answer.is_some();
        if !pressed && button == PRIMARY_POINTER_BUTTON && display_pointer_claimed() {
            action = handle_display_confirmation_pointer(state, button, button_state);
        } else if !pressed && button == PRIMARY_POINTER_BUTTON && polkit_pointer_claimed() {
            action = handle_polkit_pointer_button(state, button, button_state)
                .unwrap_or(DesktopAction::None);
        } else if let Some(answer) = retained_portal_release {
            action = answer;
        } else if let Some(answer) = media_warning_button(state, button, pressed) {
            action = answer;
        } else if let Some(answer) = autoscroll_answer {
            action = answer;
        } else {
            // An active or pending title-bar carry owns the whole gesture; additional button
            // presses during it are absorbed rather than reaching the client program or desktop
            // underneath.
            let carrying = {
                let generation = generation_state(state);
                generation.drag.is_some() || generation.pending_drag.is_some()
            };
            if button_state == DesktopPointerButtonState::Pressed {
                // A new press cannot belong to an older button still
                // waiting to establish a title-bar drag.
                cancel_pending_window_drag(state, None);
            }
            // Check before credential/portal routes so a prompt over the countdown does not steal
            // Keep clicks.
            let pointer_owner = InteractionRoute::of(state).pointer();
            if button_state == DesktopPointerButtonState::Released
                && generation_state(state)
                    .portal_pointer_buttons
                    .contains(&button)
            {
                // The down belongs to the former portal owner even if
                // answering it removed that owner's visible surface.
                action = handle_portal_pointer_button(state, button, button_state)
                    .expect("the retained portal press owns its release");
            } else if pointer_owner == InteractionOwner::DisplayConfirmation {
                action = handle_display_confirmation_pointer(state, button, button_state);
            } else if pointer_owner == InteractionOwner::Authentication {
                let polkit_action = handle_polkit_pointer_button(state, button, button_state)
                    .unwrap_or(DesktopAction::None);
                action = polkit_action;
            } else if pointer_owner == InteractionOwner::Shell
                && ((!dwell_panel_claims && capture_indicator_claims(state, state.pointer))
                    || keyboard_capture_pointer_pending(state))
            {
                action = keyboard_capture_pointer(state, button, button_state, physical)
                    .unwrap_or(DesktopAction::None);
            } else if pointer_owner == InteractionOwner::ShortcutPrompt {
                let shortcut_action = shortcut_prompt_pointer(state, button, button_state)
                    .unwrap_or(DesktopAction::None);
                action = shortcut_action;
            } else if let Some(portal_action) = (matches!(
                pointer_owner,
                InteractionOwner::PortalConsent | InteractionOwner::Print
            ) || (pointer_owner == InteractionOwner::Shell
                && !dwell_panel_claims
                && (generation_state(state).portal_print.is_some()
                    || portal_indicator_claims(state, state.pointer))))
            .then(|| handle_portal_pointer_button(state, button, button_state))
            .flatten()
            {
                action = portal_action;
                // Consent and active-capture controls are modal shell
                // UI. The same press must never reach shell furniture
                // or the application underneath.
            } else if let Some(camera_action) = (pointer_owner == InteractionOwner::Shell
                && (!dwell_panel_claims || !pressed))
                .then(|| handle_camera_awareness_pointer_button(state, button, button_state))
                .flatten()
            {
                // A retained Camera-awareness press still owns its release.
                action = camera_action;
            } else if pointer_owner == InteractionOwner::Snip {
                // The snipping tool covers every screen, so pointer buttons
                // never scroll, arm, or activate shell chrome beneath it.
                action = match button_state {
                    DesktopPointerButtonState::Pressed => {
                        handle_pointer_press(state, target_window, button, true)
                    }
                    DesktopPointerButtonState::Released => snip_state(state)
                        .filter(|snip| snip.drag.is_some_and(|drag| drag.button == button))
                        .map_or(DesktopAction::None, |snip| finish_snip_drag(state, &snip)),
                };
            } else {
                // Before the press is resolved, so it is answered by the
                // strip as the person pressing it sees it rather than as
                // the last motion left it.
                if !dwell_panel_claims {
                    settle_bar_open(state);
                }
                match button_state {
                    DesktopPointerButtonState::Pressed => {
                        if button == PRIMARY_POINTER_BUTTON && !dwell_panel_claims {
                            bar_projection_button(state, true);
                        }
                        if button == PRIMARY_POINTER_BUTTON
                            && !dwell_panel_claims
                            && open_tray_menu(state).is_some_and(|(_, layout)| {
                                layout
                                    .panels
                                    .iter()
                                    .any(|panel| panel.panel.contains(state.pointer))
                            })
                        {
                            tray_menu_button(true);
                        }
                        action = if (!dwell_panel_claims
                            && (bar_scroll_button(state, button)
                                || panel_scroll_button(state, button)))
                            || carrying
                        {
                            DesktopAction::None
                        } else if pointer_owner == InteractionOwner::WidgetPicker {
                            handle_widget_picker_button(state, button, button_state)
                        } else if button == PRIMARY_POINTER_BUTTON {
                            match press_shell_button(state) {
                                Some(PressedShellButton::Bar) => {
                                    arm_bar_button_drag(state, button);
                                    DesktopAction::None
                                }
                                Some(PressedShellButton::Ordinary) => DesktopAction::None,
                                None => handle_pointer_press(state, target_window, button, true),
                            }
                        } else {
                            handle_pointer_press(state, target_window, button, true)
                        };
                    }
                    DesktopPointerButtonState::Released => {
                        if pointer_owner == InteractionOwner::WidgetPicker {
                            action = handle_widget_picker_button(state, button, button_state);
                        } else {
                            if generation_state(state)
                                .pending_drag
                                .is_some_and(|drag| drag.button == button)
                            {
                                // Backends may fold final motion into release; promote real drags
                                // before release.
                                continue_pending_window_drag(state);
                            }
                            if let Some(drag) =
                                drag_state(state).filter(|drag| drag.button == button)
                            {
                                continue_window_drag(state);
                                if let Some(target) = window_snap_target(state, drag) {
                                    place_window_in_slot(
                                        state,
                                        drag.window,
                                        target.area,
                                        target.slot,
                                    );
                                } else {
                                    // Let go while moving fast, it flies on;
                                    // a snap, a tile and the camera inset
                                    // keep their drops.
                                    super::window_physics::throw_window(state, drag);
                                }
                                update_generation_state(state, |generation| {
                                    generation.drag = None;
                                });
                                drop_tiled_window(state, drag.window);
                                // The camera inset lands in the corner
                                // nearest to where it was let go.
                                if is_camera_inset(state, drag.window) {
                                    action = drop_camera_inset(state, drag.window);
                                }
                            }
                            if resize_state(state).is_some_and(|resize| resize.button == button) {
                                continue_window_resize(state);
                                update_generation_state(state, |generation| {
                                    generation.resize = None;
                                });
                            }
                            if bar_button_drag_state(state)
                                .is_some_and(|drag| drag.button == button)
                            {
                                continue_bar_button_drag(state);
                                update_generation_state(state, |generation| {
                                    generation.bar_drag = None;
                                });
                            }
                            if settings_state(state)
                                .and_then(|settings| settings.drag)
                                .is_some_and(|drag| drag.button == button)
                            {
                                continue_tile_drag(state);
                                update_settings(state, |settings| settings.drag = None);
                            }
                            if settings_state(state)
                                .and_then(|settings| settings.scale_drag)
                                .is_some_and(|drag| drag.button == button)
                            {
                                continue_scale_drag(state);
                                update_settings(state, |settings| settings.scale_drag = None);
                            }
                            // Any button can hold a scrollbar thumb, so scroll drags end outside
                            // the primary-button guard while keeping the scrolled position.
                            end_menu_scroll_drag(button);
                            end_panel_scroll_drag(button);
                            end_row_scroll_drag(button);
                            end_bar_scroll_drag(button);
                            if button == PRIMARY_POINTER_BUTTON {
                                end_menu_search_drag();
                                if let Some(target) = release_shell_button(state) {
                                    action = match target {
                                        ShellButtonTarget::DwellController {
                                            identity,
                                            control,
                                            rectangle,
                                        } => dispatch_dwell_controller(
                                            state, identity, control, rectangle,
                                        ),
                                        ShellButtonTarget::NotificationDetail(press) => {
                                            dispatch_notification_detail_press(state, press)
                                        }
                                        ShellButtonTarget::WindowRecovery(press) => {
                                            dispatch_window_recovery_press(state, press)
                                        }
                                        ShellButtonTarget::TrayOverflow(press) => {
                                            release_tray_overflow_press(state, press)
                                        }
                                        ShellButtonTarget::TrayMenu(press) => {
                                            dispatch_tray_menu_press(state, press)
                                        }
                                        ShellButtonTarget::Notification(press) => {
                                            dispatch_notification_press(state, press)
                                        }
                                        _ => handle_pointer_press(
                                            state,
                                            target_window,
                                            button,
                                            false,
                                        ),
                                    };
                                }
                            }
                        }
                    }
                }
            }
            // A modal surface can take the release after a title-bar
            // press began. The button is up either way, so no pending
            // carry may survive it.
            if button_state == DesktopPointerButtonState::Released {
                cancel_pending_window_drag(state, Some(button));
            }
        }
        // Runs after normal press handling (dismissing menus, raising the window); the broker
        // withholds the press from the client and replays it as a click if the pointer never
        // travels.
        if physical && pressed && !autoscroll_took && !dwell_panel_claims {
            begin_autoscroll(state, target_window, button);
        }
        if button == PRIMARY_POINTER_BUTTON && !pressed {
            release_desktop_grid_press(state);
            release_switcher_press(state);
            release_notification_center_press(state);
            end_tray_overflow_press();
            tray_menu_button(false);
            bar_projection_button(state, false);
            synchronize_window_menu(state);
        }
        // A plain press the shell did nothing with, on its text, goes on to
        // select it; a right press on a control offers to copy its text.
        if pressed {
            shown_text::after_press(state, button, &action, target_window);
            let opened = shell_menus_open(state) > menus_before;
            shown_text::after_secondary_press(state, button, opened, target_window);
        }
        action
    })
}

/// How many of the shell's own menus a secondary press can open are open.
fn shell_menus_open(state: &DesktopState) -> usize {
    let generation = generation_state(state);
    [
        generation.bar_menu.is_some(),
        generation.desktop_menu.is_some(),
        generation.status_menu.is_some(),
        generation.window_menu.is_some(),
    ]
    .into_iter()
    .filter(|open| *open)
    .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_core::desktop_protocol::{InputCancelReason, InputRoutingEvent};
    fn state() -> DesktopState {
        reset_direct_input();
        reset_onscreen_keyboard();
        reset_menu_session();
        let mut state = super::super::tests::click_focus_state();
        retire_pointer_input(&mut state);
        state
    }
    fn touch(
        state: &mut DesktopState,
        _contact: i32,
        micros: u64,
        change: ShellTouchChange,
    ) -> DesktopAction {
        receive_input_routing(
            state,
            InputRoutingEvent::Touch {
                input: ShellTouchEvent {
                    device: 7,
                    target: ShellInputTarget::Scene { epoch: 3 },
                    time: InputTime { epoch: 1, micros },
                    change,
                    press_sequence: None,
                },
            },
        )
    }
    fn menu_position(state: &DesktopState) -> Point {
        let button = menu_button_rect(ShellOutput::sized(state.outputs[0]));
        Point {
            x: f64::from(button.x) + 2.0,
            y: f64::from(button.y) + 2.0,
        }
    }
    #[test]
    fn device_removal_cancels_direct_capture_without_clicking_or_clearing_other_receipts() {
        let mut state = state();
        let position = menu_position(&state);
        touch(
            &mut state,
            0,
            100,
            ShellTouchChange::Down {
                contact: 0,
                position,
            },
        );
        assert!(direct_input_has_owner());
        let time = InputTime {
            epoch: 1,
            micros: 100,
        };
        DIRECT_INPUT.with(|input| {
            let mut input = input.borrow_mut();
            input.client_contacts.push_back((
                DirectInputSource::Touch {
                    device: 7,
                    contact: 1,
                },
                time,
            ));
            input.client_contacts.push_back((
                DirectInputSource::Touch {
                    device: 8,
                    contact: 1,
                },
                time,
            ));
            input.pen_positions.insert((7, 1), (time, position));
            input.pen_positions.insert((8, 1), (time, position));
            input.mouse_buttons.insert(SECONDARY_POINTER_BUTTON);
        });
        receive_input_routing(&mut state, InputRoutingEvent::DeviceRemoved { device: 7 });
        assert!(!direct_input_has_owner());
        touch(&mut state, 0, 101, ShellTouchChange::Up { contact: 0 });
        assert!(open_menu_output(&state).is_none());
        DIRECT_INPUT.with(|input| {
            let input = input.borrow();
            assert_eq!(input.client_contacts.len(), 1);
            assert_eq!(
                input.client_contacts[0].0,
                DirectInputSource::Touch {
                    device: 8,
                    contact: 1
                }
            );
            assert!(!input.pen_positions.contains_key(&(7, 1)));
            assert!(input.pen_positions.contains_key(&(8, 1)));
            assert!(input.mouse_buttons.contains(&SECONDARY_POINTER_BUTTON));
        });
        reset_direct_input();
    }

    #[test]
    fn shell_touch_captures_one_control_preserves_mouse_facts_and_cancel_never_clicks() {
        let mut state = state();
        let position = menu_position(&state);
        let pointer = state.pointer;
        touch(
            &mut state,
            0,
            100,
            ShellTouchChange::Down {
                contact: 0,
                position,
            },
        );
        assert!(direct_input_has_owner());
        assert_eq!(state.pointer, pointer);
        touch(
            &mut state,
            1,
            101,
            ShellTouchChange::Down {
                contact: 1,
                position,
            },
        );
        touch(&mut state, 1, 102, ShellTouchChange::Up { contact: 1 });
        assert!(direct_input_has_owner());
        assert!(open_menu_output(&state).is_none());
        touch(
            &mut state,
            0,
            103,
            ShellTouchChange::Cancel {
                contact: 0,
                reason: InputCancelReason::LostContact,
            },
        );
        assert!(!direct_input_has_owner());
        touch(&mut state, 0, 104, ShellTouchChange::Up { contact: 0 });
        assert!(open_menu_output(&state).is_none());
        touch(
            &mut state,
            0,
            200,
            ShellTouchChange::Down {
                contact: 0,
                position,
            },
        );
        touch(&mut state, 0, 201, ShellTouchChange::Up { contact: 0 });
        assert!(open_menu_output(&state).is_some());
        assert_eq!(state.pointer, pointer);
        reset_menu_session();
    }
    #[test]
    fn stale_target_time_and_competing_mouse_cannot_finish_a_rich_control() {
        let mut state = state();
        let position = menu_position(&state);
        touch(
            &mut state,
            0,
            100,
            ShellTouchChange::Down {
                contact: 0,
                position,
            },
        );
        direct_shell_touch(
            &mut state,
            ShellTouchEvent {
                device: 7,
                target: ShellInputTarget::Scene { epoch: 4 },
                time: InputTime {
                    epoch: 1,
                    micros: 110,
                },
                change: ShellTouchChange::Up { contact: 0 },
                press_sequence: None,
            },
        );
        touch(&mut state, 0, 90, ShellTouchChange::Up { contact: 0 });
        assert!(direct_input_has_owner());
        direct_mouse_button(
            &mut state,
            PRIMARY_POINTER_BUTTON,
            DesktopPointerButtonState::Pressed,
        );
        assert!(!direct_input_has_owner());
        touch(&mut state, 0, 120, ShellTouchChange::Up { contact: 0 });
        touch(
            &mut state,
            0,
            130,
            ShellTouchChange::Down {
                contact: 0,
                position,
            },
        );
        assert!(!direct_input_has_owner());
        direct_mouse_button(
            &mut state,
            PRIMARY_POINTER_BUTTON,
            DesktopPointerButtonState::Released,
        );
        assert!(open_menu_output(&state).is_none());
    }
    #[test]
    fn real_client_contact_focuses_only_the_exact_live_connection_without_pointer_input() {
        let mut state = state();
        state.windows[0].client_connection = 11;
        let source = DirectInputSource::Touch {
            device: 7,
            contact: 0,
        };
        let time = InputTime {
            epoch: 1,
            micros: 100,
        };
        let pointer = state.pointer;
        let previous = state.focused_window;
        let geometry: BTreeMap<_, _> = state
            .windows
            .iter()
            .map(|window| (window.id, (window.rectangle, window.presentation)))
            .collect();
        direct_client_contact(&mut state, 1, 12, source, time);
        assert_eq!(state.focused_window, previous);
        assert_eq!(
            direct_client_contact(&mut state, 1, 11, source, time),
            DesktopAction::None
        );
        assert_eq!(state.focused_window, Some(1));
        assert_eq!(state.windows.last().unwrap().id, 1);
        assert_eq!(state.pointer, pointer);
        assert_eq!(
            geometry,
            state
                .windows
                .iter()
                .map(|window| (window.id, (window.rectangle, window.presentation)))
                .collect()
        );
        update_generation_state(&mut state, |generation| {
            generation.lock = Some(Lock::default())
        });
        state.focused_window = None;
        direct_client_contact(
            &mut state,
            1,
            11,
            source,
            InputTime {
                micros: 200,
                ..time
            },
        );
        assert_eq!(state.focused_window, None);
    }
    #[test]
    fn direct_menu_field_uses_existing_caret_drag_and_cancel_ends_ownership() {
        let mut state = state();
        let position = menu_position(&state);
        touch(
            &mut state,
            0,
            100,
            ShellTouchChange::Down {
                contact: 0,
                position,
            },
        );
        touch(&mut state, 0, 101, ShellTouchChange::Up { contact: 0 });
        update_menu_query(|editor| {
            editor.insert_str("abcdef");
        });
        let layout = menu_layout(ShellOutput::sized(state.outputs[0])).unwrap();
        let position = Point {
            x: f64::from(layout.search_text.x) + 1.0,
            y: f64::from(layout.search.y) + f64::from(layout.search.height) / 2.0,
        };
        touch(
            &mut state,
            0,
            200,
            ShellTouchChange::Down {
                contact: 0,
                position,
            },
        );
        assert_eq!(menu_session().editor.caret(), 0);
        let far = Point {
            x: f64::from(layout.search_text.x) + f64::from(text_width(body_font(), "abc")),
            ..position
        };
        touch(
            &mut state,
            0,
            210,
            ShellTouchChange::Motion {
                contact: 0,
                position: far,
            },
        );
        assert!(menu_session().editor.selected_text().is_some());
        touch(
            &mut state,
            0,
            220,
            ShellTouchChange::Cancel {
                contact: 0,
                reason: InputCancelReason::LostContact,
            },
        );
        assert!(MENU_SEARCH_PRESS.with(|press| press.borrow().is_none()));
        let selected = menu_session().editor.selected_text().map(str::to_owned);
        touch(
            &mut state,
            0,
            230,
            ShellTouchChange::Motion {
                contact: 0,
                position,
            },
        );
        assert_eq!(
            menu_session().editor.selected_text().map(str::to_owned),
            selected
        );
        reset_menu_session();
    }

    #[test]
    fn mapped_pen_primary_and_tip_share_one_logical_press_until_the_last_up() {
        let mut state = state();
        let position = menu_position(&state);
        let target = ShellInputTarget::Scene { epoch: 3 };
        let tablet = |state: &mut DesktopState, micros, change| {
            direct_shell_tablet(
                state,
                target,
                DesktopTabletEvent {
                    device: 7,
                    tool: u64::MAX,
                    time: InputTime { epoch: 1, micros },
                    change,
                    press_sequence: None,
                },
            )
        };
        tablet(
            &mut state,
            100,
            DesktopTabletChange::ProximityIn {
                axes: seeddesk_core::desktop_protocol::TabletToolAxes {
                    position: Some(position),
                    ..Default::default()
                },
            },
        );
        tablet(&mut state, 110, DesktopTabletChange::Tip { down: true });
        tablet(
            &mut state,
            120,
            DesktopTabletChange::Button {
                button: PRIMARY_POINTER_BUTTON,
                state: DesktopPointerButtonState::Pressed,
            },
        );
        assert_eq!(DIRECT_INPUT.with(|input| input.borrow().holds.len()), 2);
        tablet(&mut state, 130, DesktopTabletChange::Tip { down: false });
        assert!(direct_input_has_owner());
        assert!(open_menu_output(&state).is_none());
        tablet(
            &mut state,
            140,
            DesktopTabletChange::Button {
                button: PRIMARY_POINTER_BUTTON,
                state: DesktopPointerButtonState::Released,
            },
        );
        assert!(!direct_input_has_owner());
        assert!(open_menu_output(&state).is_some());
        reset_menu_session();
    }
}
