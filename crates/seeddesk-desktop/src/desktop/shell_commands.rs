use super::*;

/// Toggles the Start menu on pointed_bar_output (ignored behind lock/auth curtains or snipping).
/// Opening it dismisses the display settings panel and calendar, which share the bar's single open
/// surface.
pub(super) fn toggle_menu(state: &mut DesktopState) {
    let generation = generation_state(state);
    if generation.locked()
        || generation.authentication.is_some()
        || matches!(generation.shutdown, Some(ShutdownState::Confirmation(_)))
        || generation.snip.is_some()
        || generation.widget_picker.is_some()
    {
        return;
    }
    // The Menu panel and a program's own menu share the standing every panel on
    // this bar has: putting one up puts the other away.
    set_tray_menu(None);
    if open_menu_output(state).is_some() {
        update_generation_state(state, |generation| generation.menu_output = None);
        return;
    }
    let Some((index, _)) = pointed_bar_output(state) else {
        return;
    };
    open_start_menu(state, index);
}

/// Opens the Start menu on output index with a fresh session, resetting any prior search query so
/// previous filtering never hides apps on reopen.
pub(super) fn open_start_menu(state: &mut DesktopState, index: usize) {
    if held_key().is_some_and(|held| held.place == RepeatPlace::Menu) {
        set_held_key(None);
    }
    reset_menu_session();
    // Before the list is built, so its quick actions are named for what they
    // would do now rather than changing under the person a moment later.
    adopt_start_quick(state);
    let _ = menu_list();
    MENU_CATALOG_OPEN.with(|open| open.set(true));
    // Commits any active desktop rename as LeftBehind so the menu search field and grid rename do
    // not compete for keyboard focus.
    end_desktop_rename(RenameEnd::LeftBehind);
    update_generation_state(state, |generation| {
        generation.menu_output = Some(index);
        generation.settings = None;
        generation.calendar = None;
        generation.time_settings = None;
        generation.notification_center = None;
        generation.warning_window = None;
        generation.desktop_menu = None;
        generation.bar_menu = None;
    });
}

/// Handles a pointer press/release inside the open Start menu panel (clicks on panel padding
/// intentionally do not dismiss it).
/// arm_drags is true only for real presses, not releases routed through here for shell buttons, so
/// only presses grab the scrollbar thumb.
pub(super) fn handle_start_menu_press(
    state: &mut DesktopState,
    output: ShellOutput,
    button: u32,
    arm_drags: bool,
) -> DesktopAction {
    let (catalog, items) = menu_list();
    let Some(layout) = menu_layout_of(output, &items, &menu_session()) else {
        return DesktopAction::None;
    };
    let pointer = state.pointer;
    // One button down holds one thing. A thumb still held from a press whose
    // release never arrived is let go by the next press, wherever it lands,
    // rather than dragging the list about under a press meant for a row.
    if arm_drags {
        set_menu_scroll_drag(None);
    }
    if layout.search.contains(pointer) {
        press_menu_search(&layout, pointer, button);
        return DesktopAction::None;
    }
    // Every other press in the panel ends what the field had started: a pair of
    // clicks is one gesture in one place, and a press somewhere else is not part
    // of it however soon it lands.
    end_menu_search_press();
    if menu_catalog_layout_settling()
        && (layout.list.contains(pointer)
            || layout.rail.is_some_and(|rail| rail.contains(pointer))
            || layout
                .scrollbar_reach()
                .is_some_and(|reach| reach.contains(pointer)))
    {
        return DesktopAction::None;
    }
    if let Some((_, filter)) = layout
        .rail_rows
        .iter()
        .find(|(rectangle, _)| rectangle.contains(pointer))
    {
        update_menu_session(|session| {
            session.filter = *filter;
            session.first = 0;
            session.selected = 0;
        });
        return DesktopAction::None;
    }
    if let Some(row) = layout
        .rows
        .iter()
        .find(|row| row.rectangle.contains(pointer))
    {
        let Some(item) = layout.matched.get(row.matched).copied() else {
            return DesktopAction::None;
        };
        let action = items[item].action;
        if menu_action_pending(action) {
            return DesktopAction::None;
        }
        return activate_menu_action(state, action, output, &catalog);
    }
    if let Some((_, index)) = layout
        .footer_buttons
        .iter()
        .find(|(rectangle, _)| rectangle.contains(pointer))
    {
        return activate_menu_action(state, SESSION_BUTTONS[*index].action, output, &catalog);
    }
    // Hit-tests scrollbar_reach() rather than the 6px drawn bar; pressing the thumb starts a drag,
    // while track clicks page toward the pointer.
    if let Some((_, thumb)) = layout.scrollbar {
        if layout
            .scrollbar_reach()
            .is_some_and(|reach| reach.contains(pointer))
        {
            if pointer.y >= f64::from(thumb.y) && pointer.y < f64::from(thumb.bottom()) {
                if arm_drags {
                    set_menu_scroll_drag(Some(MenuScrollDrag {
                        button,
                        grip: pointer.y - f64::from(thumb.y),
                    }));
                }
            } else {
                let up = pointer.y < f64::from(thumb.y);
                step_menu_scroll(&layout, if up { -1 } else { 1 } * page_step(&layout));
            }
        }
    }
    DesktopAction::None
}

/// Updates scroll position for an active thumb drag and returns whether one is active.
/// Horizontal pointer drift outside the bar does not cancel the drag; only vertical position
/// (clamped to track ends) counts.
pub(super) fn continue_menu_scroll_drag(state: &DesktopState) -> bool {
    let Some(drag) = menu_scroll_drag() else {
        return false;
    };
    let Some((_, output)) = open_menu_output(state) else {
        return false;
    };
    let Some(layout) = menu_layout(output) else {
        return false;
    };
    let first = menu_row_at_thumb(&layout, state.pointer.y - drag.grip);
    if first != layout.first {
        let rows = i64::try_from(first).expect("a first row index fits i64")
            - i64::try_from(layout.first).expect("a first row index fits i64");
        step_menu_scroll(&layout, rows);
    }
    true
}

/// Handles search-field press: primary button places caret/drags, double-clicks word, triple-clicks
/// line, or extends with Shift.
/// Non-primary buttons cancel composition/multi-click state and still swallow the press so it never
/// reaches windows behind the panel.
pub(super) fn press_menu_search(layout: &MenuLayout, pointer: Point, button: u32) {
    if button != PRIMARY_POINTER_BUTTON {
        cancel_shell_composition();
        end_menu_search_press();
        return;
    }
    // A Shift-click is always the extension of what is already selected, never
    // the second half of a pair: somebody holding Shift is aiming at an end of
    // a selection rather than clicking twice in one place.
    let extend = held_modifiers().shift;
    let count = if extend {
        1
    } else {
        taken_menu_search_press(pointer).map_or(1, |previous| previous.count % 3 + 1)
    };
    let editor = menu_session().editor;
    let caret = menu_text_hit_test(layout, &editor, pointer);
    let offset = caret.byte;
    cancel_shell_composition();
    match count {
        2 => move_menu_caret(|editor| {
            editor.place_caret(offset, false);
            editor.move_word_right(false);
            editor.move_word_left(true);
        }),
        3 => move_menu_caret(Editor::select_all),
        _ => move_menu_caret(|editor| editor.place_caret_position(caret, extend)),
    }
    set_menu_search_press(Some(MenuSearchPress {
        at: menu_search_time(),
        position: pointer,
        count,
        // Only a press that placed a caret sweeps: after a word or a line has
        // been taken, the anchor is an end of that selection and dragging from
        // it would tear the selection apart rather than grow it.
        dragging: count == 1,
    }));
}

/// Sweeps the search-field selection during an active drag and returns whether one is active.
/// Continues even if the pointer leaves the field so users can drag-select to the end of the line.
pub(super) fn continue_menu_search_drag(state: &DesktopState) -> bool {
    if !menu_search_press().is_some_and(|press| press.dragging) {
        return false;
    }
    let Some((_, output)) = open_menu_output(state) else {
        return false;
    };
    let Some(layout) = menu_layout(output) else {
        return false;
    };
    let editor = menu_session().editor;
    let caret = menu_text_hit_test(&layout, &editor, state.pointer);
    move_menu_caret(|editor| editor.place_caret_position(caret, true));
    true
}

/// Ends the sweep a press started, leaving the press itself standing: the
/// button coming up is what finishes a selection, and the press it belonged to
/// is still the first half of the pair a second click would complete.
pub(super) fn end_menu_search_drag() {
    MENU_SEARCH_PRESS.with(|press| {
        if let Some(press) = press.borrow_mut().as_mut() {
            press.dragging = false;
        }
    });
}

pub(super) fn menu_search_press() -> Option<MenuSearchPress> {
    MENU_SEARCH_PRESS.with(|press| *press.borrow())
}

pub(super) fn set_menu_search_press(press: Option<MenuSearchPress>) {
    MENU_SEARCH_PRESS.with(|held| *held.borrow_mut() = press);
}

/// Forgets the press inside the field entirely, which ends both the pair it
/// could have been half of and any sweep it started.
pub(super) fn end_menu_search_press() {
    set_menu_search_press(None);
}

/// The press a new one at `pointer` continues, if one is still standing close
/// enough and recent enough to be the same gesture. Taking it is what makes a
/// press that lands elsewhere, or arrives too late, the first of a new pair.
pub(super) fn taken_menu_search_press(pointer: Point) -> Option<MenuSearchPress> {
    MENU_SEARCH_PRESS.with(|press| {
        press.borrow_mut().take().filter(|previous| {
            menu_search_time().saturating_duration_since(previous.at) <= START_SEARCH_PRESS_INTERVAL
                && (previous.position.x - pointer.x).hypot(previous.position.y - pointer.y)
                    <= START_SEARCH_PRESS_DISTANCE
        })
    })
}

fn menu_search_time() -> Instant {
    #[cfg(test)]
    if let Some(now) = TEST_MENU_SEARCH_TIME.with(|time| *time.borrow()) {
        return now;
    }
    seeddesk_core::clock::behaviour()
}

/// How many rows one page of the list is: everything on screen but the row a
/// person is looking at, so paging keeps a line of context.
pub(super) fn page_step(layout: &MenuLayout) -> i64 {
    i64::try_from(layout.shown.saturating_sub(1).max(1)).expect("a shown row count fits i64")
}

/// Scrolls the menu list by rows without dragging the keyboard selection along, pulling selection
/// back into view only if it would go off-screen.
pub(super) fn step_menu_scroll(layout: &MenuLayout, rows: i64) {
    let last = i64::try_from(layout.matched.len().saturating_sub(layout.shown))
        .expect("a listed program count fits i64");
    let first = (i64::try_from(layout.first).expect("a first row index fits i64") + rows)
        .clamp(0, last.max(0));
    let first = usize::try_from(first).expect("a clamped first row index fits usize");
    let selected = layout
        .selected
        .clamp(first, first.saturating_add(layout.shown.saturating_sub(1)));
    update_menu_session(|session| {
        session.first = first;
        session.selected = selected.min(layout.matched.len().saturating_sub(1));
    });
}

pub(super) fn step_menu_selection(layout: &MenuLayout, rows: i64) {
    if layout.matched.is_empty() {
        return;
    }
    let last = i64::try_from(layout.matched.len() - 1).expect("a listed program count fits i64");
    let selected = (i64::try_from(layout.selected).expect("a selected row index fits i64") + rows)
        .clamp(0, last);
    let selected = usize::try_from(selected).expect("a clamped row index fits usize");
    update_menu_session(|session| {
        session.selected = selected;
        session.first = menu_first_row(layout, selected);
    });
}

pub(super) fn menu_first_row(layout: &MenuLayout, selected: usize) -> usize {
    if selected < layout.first {
        return selected;
    }
    let last_shown = layout.first + layout.shown.saturating_sub(1);
    if selected > last_shown {
        return selected + 1 - layout.shown.max(1);
    }
    layout.first
}

pub(super) fn activate_menu_action(
    state: &mut DesktopState,
    action: MenuAction,
    output: ShellOutput,
    catalog: &[program::Application],
) -> DesktopAction {
    update_generation_state(state, |generation| generation.menu_output = None);
    match action {
        MenuAction::Launch {
            application_id,
            width,
            height,
        } => launch_registered_application(
            application_id,
            centered_in_work_area(output, width, height),
        ),
        MenuAction::LaunchCatalog(index) => catalog_applications()
            .get(index)
            .map_or(DesktopAction::None, |application| {
                launch_catalog_application(application, output)
            }),
        // Resolved against the very catalog the row was drawn from, which is
        // what makes the program that starts the program the row named.
        MenuAction::LaunchEntry(index) => catalog
            .get(index)
            .map_or(DesktopAction::None, |application| {
                launch_desktop_entry(state, application, output)
            }),
        MenuAction::Suspend => request_suspend(state),
        MenuAction::Lock => {
            let recording = stop_recording(state);
            desktop_actions([recording, lock_desktop(state)])
        }
        MenuAction::SessionEnd(directive) => {
            begin_shutdown_confirmation(state, output, directive);
            DesktopAction::None
        }
        MenuAction::Desktop(command) => run_desktop_command(state, command, Some(output)),
        // The broker puts the copy back in every form it was kept in; this
        // desktop only names which one.
        MenuAction::RestoreClipboard(entry) => DesktopAction::RestoreClipboardHistory { entry },
        MenuAction::InsertEmoji(index) => insert_emoji(state, index),
    }
}

/// Older generations without session_end_directive default to PowerOff.
pub(super) fn requested_session_end_directive(generation: &GenerationState) -> SessionDirective {
    generation
        .session_end_directive
        .unwrap_or(SessionDirective::PowerOff)
}

/// Opens the only destructive confirmation this desktop owns. Merely opening
/// it changes no application or broker resource: that is what makes the first
/// Start-menu activation unconditionally safe for every terminal action.
pub(super) fn begin_shutdown_confirmation(
    state: &mut DesktopState,
    output: ShellOutput,
    directive: SessionDirective,
) {
    let output = state
        .outputs
        .iter()
        .position(|rectangle| *rectangle == output.rectangle)
        .unwrap_or_else(|| shutdown_output_index(state, 0));
    open_shutdown_confirmation(state, output, directive);
}

pub(super) fn open_shutdown_confirmation(
    state: &mut DesktopState,
    output: usize,
    directive: SessionDirective,
) {
    let generation = generation_state(state);
    if generation.locked() || generation.authentication.is_some() || generation.shutdown.is_some() {
        return;
    }
    let restore_focus = state.focused_window;
    set_tray_menu(None);
    update_generation_state(state, |generation| {
        generation.menu_output = None;
        generation.settings = None;
        generation.calendar = None;
        generation.time_settings = None;
        generation.window_menu = None;
        generation.desktop_menu = None;
        generation.bar_menu = None;
        generation.drag = None;
        generation.pending_drag = None;
        generation.resize = None;
        generation.bar_drag = None;
        generation.switcher = None;
        generation.super_tap = false;
        generation.session_end_directive = Some(directive);
        generation.shutdown = Some(ShutdownState::Confirmation(ShutdownConfirmation {
            owner: *GENERATION_PROCESS_IDENTITY,
            output,
            restore_focus,
            choice: ShutdownConfirmationChoice::Cancel,
        }));
    });
    // The sheet, not an application behind it, owns the keyboard until the
    // choice is made. Confirmation cancellation restores this exact focus if
    // the window still exists and is still shown.
    state.focused_window = None;
}

pub(super) fn shutdown_output_index(state: &DesktopState, preferred: usize) -> usize {
    if preferred < state.outputs.len() {
        return preferred;
    }
    state
        .outputs
        .iter()
        .position(|output| output.contains(state.pointer))
        .unwrap_or(0)
}

/// Gives the keyboard back to the window a session-ending surface took it
/// from. Behind the lock screen no window has it back: the lock remembers
/// which one to restore once it is lifted, and until then it keeps every key.
pub(super) fn restore_shutdown_focus(state: &mut DesktopState, focused: Option<u64>) {
    let generation = generation_state(state);
    if generation.locked() || generation.authentication.is_some() {
        return;
    }
    state.focused_window = focused
        .filter(|window| window_may_hold_focus(state, *window))
        .or_else(|| topmost_shown_window(state));
}

pub(super) fn cancel_shutdown_confirmation(state: &mut DesktopState) {
    let restore = match generation_state(state).shutdown.clone() {
        Some(ShutdownState::Confirmation(confirmation)) => confirmation.restore_focus,
        _ => return,
    };
    update_generation_state(state, |generation| {
        generation.shutdown = None;
        generation.session_end_directive = None;
    });
    restore_shutdown_focus(state, restore);
}

/// Starts a shutdown transaction with queued actions: one broker round trip dispatches one action,
/// and windows enter asked_windows only when their close request actually leaves this generation.
pub(super) fn confirm_shutdown(state: &mut DesktopState) {
    let mut generation = owned_generation_state(state);
    let Some(ShutdownState::Confirmation(confirmation)) = generation.shutdown.take() else {
        return;
    };
    crate::cue::play_event(crate::cue::Event::Logout);
    let directive = requested_session_end_directive(&generation);
    generation.session_end_directive = Some(directive);
    restore_shutdown_focus(state, confirmation.restore_focus);
    let transaction = generation.next_shutdown_transaction.wrapping_add(1).max(1);
    generation.next_shutdown_transaction = transaction;
    let mut pending = VecDeque::with_capacity(
        1 + state.captures.len() + state.windows.len().min(MAX_SHUTDOWN_TRACKED_WINDOWS),
    );
    pending.push_back(ShutdownOperation::QueryParticipants);
    for capture in &state.captures {
        pending.push_back(ShutdownOperation::StopCapture {
            capture: capture.capture,
        });
    }
    for window in state.windows.iter().take(MAX_SHUTDOWN_TRACKED_WINDOWS) {
        pending.push_back(ShutdownOperation::CloseWindow { window: window.id });
    }
    generation.shutdown = Some(ShutdownState::Running(ShutdownTransaction {
        owner: *GENERATION_PROCESS_IDENTITY,
        transaction,
        output: shutdown_output_index(state, confirmation.output),
        stage: ShutdownProgressStage::Grace,
        grace_remaining_micros: SHUTDOWN_GRACE_MICROS,
        asked_windows: BTreeSet::new(),
        asked_captures: BTreeSet::new(),
        pending,
        query_sent: false,
        end_sent: false,
        capacity_exhausted: state.windows.len() > MAX_SHUTDOWN_TRACKED_WINDOWS,
    }));
    write_generation_state(state, generation);
}

pub(super) fn cancel_running_shutdown(state: &mut DesktopState) -> DesktopAction {
    let negotiated = match generation_state(state).shutdown.clone() {
        Some(ShutdownState::Running(transaction)) => transaction.query_sent || transaction.end_sent,
        _ => return DesktopAction::None,
    };
    let transaction =
        generation_state(state)
            .shutdown
            .as_ref()
            .and_then(|shutdown| match shutdown {
                ShutdownState::Running(transaction) => Some(transaction.transaction),
                ShutdownState::Confirmation(_) => None,
            });
    update_generation_state(state, |generation| {
        generation.shutdown = None;
        generation.session_end_directive = None;
    });
    transaction
        .filter(|_| negotiated)
        .map_or(DesktopAction::None, |transaction| {
            DesktopAction::SetEndSessionPhase {
                transaction,
                phase: EndSessionPhase::Cancel,
            }
        })
}

pub(super) fn force_running_shutdown(state: &mut DesktopState) -> DesktopAction {
    let generation = generation_state(state);
    if !matches!(generation.shutdown, Some(ShutdownState::Running(_))) {
        return DesktopAction::None;
    }
    let directive = requested_session_end_directive(&generation);
    // Clear consent state before emitting the directive so late or repeated events cannot
    // re-trigger it.
    update_generation_state(state, |generation| {
        generation.shutdown = None;
        generation.session_end_directive = None;
    });
    DesktopAction::SessionDirective { directive }
}

/// Cancel shutdown confirmations and transactions on generation replacement because consent and
/// D-Bus state are process-local.
pub(super) fn safely_restore_shutdown(state: &mut DesktopState) {
    let shutdown = generation_state(state).shutdown.clone();
    match shutdown {
        Some(ShutdownState::Confirmation(confirmation))
            if confirmation.owner != *GENERATION_PROCESS_IDENTITY =>
        {
            update_generation_state(state, |generation| {
                generation.shutdown = None;
                generation.session_end_directive = None;
            });
            restore_shutdown_focus(state, confirmation.restore_focus);
        }
        Some(ShutdownState::Running(transaction))
            if transaction.owner != *GENERATION_PROCESS_IDENTITY =>
        {
            update_generation_state(state, |generation| {
                generation.shutdown = None;
                generation.session_end_directive = None;
                if transaction.query_sent || transaction.end_sent {
                    generation.cancel_restored_shutdown = Some(transaction.transaction);
                }
            });
        }
        _ => {}
    }
}

pub(super) fn wait_for_shutdown_blockers(state: &mut DesktopState) {
    update_generation_state(state, |generation| {
        if let Some(ShutdownState::Running(transaction)) = generation.shutdown.as_mut() {
            transaction.stage = ShutdownProgressStage::Grace;
            transaction.grace_remaining_micros = SHUTDOWN_GRACE_MICROS;
        }
    });
}

pub(super) fn advance_shutdown(state: &mut DesktopState, elapsed_micros: u64) {
    update_generation_state(state, |generation| {
        let Some(ShutdownState::Running(transaction)) = generation.shutdown.as_mut() else {
            return;
        };
        if transaction.stage != ShutdownProgressStage::Grace {
            return;
        }
        transaction.grace_remaining_micros = transaction
            .grace_remaining_micros
            .saturating_sub(elapsed_micros);
        if transaction.grace_remaining_micros == 0 {
            transaction.stage = ShutdownProgressStage::NeedsAttention;
        }
    });
}

pub(super) fn logout_inhibitors(
    state: &DesktopState,
) -> impl Iterator<Item = &ApplicationInhibitor> {
    state
        .application_session_control
        .inhibitors
        .iter()
        .filter(|inhibitor| inhibitor.flags & INHIBIT_LOGOUT != 0)
}

pub(super) fn logout_inhibitor_count(state: &DesktopState) -> u64 {
    logout_inhibitors(state)
        .map(|inhibitor| u64::from(inhibitor.count))
        .sum()
}

pub(super) fn end_session_participant_count(state: &DesktopState) -> u64 {
    state
        .application_session_control
        .participants
        .iter()
        .map(|participant| u64::from(participant.count))
        .sum()
}

pub(super) fn participant_is(
    participant: &ApplicationEndSessionParticipant,
    transaction: u64,
    expected: ParticipantState,
) -> bool {
    participant.transaction == Some(transaction) && participant.state == expected
}

pub(super) fn pending_has(
    pending: &VecDeque<ShutdownOperation>,
    operation: ShutdownOperation,
) -> bool {
    pending.iter().any(|candidate| *candidate == operation)
}

pub(super) fn queued_close_windows(pending: &VecDeque<ShutdownOperation>) -> BTreeSet<u64> {
    pending
        .iter()
        .filter_map(|operation| match operation {
            ShutdownOperation::CloseWindow { window } => Some(*window),
            _ => None,
        })
        .collect()
}

/// Do not close descendant windows; they are typically save/discard prompts from the parent's
/// close.
pub(super) fn is_shutdown_response_dialog(
    state: &DesktopState,
    window: &DesktopWindow,
    known: &BTreeSet<u64>,
) -> bool {
    let mut parent = window.parent;
    for _ in 0..state.windows.len().min(MAX_SHUTDOWN_TRACKED_WINDOWS) {
        let Some(id) = parent else {
            return false;
        };
        if known.contains(&id) {
            return true;
        }
        parent = state
            .windows
            .iter()
            .find(|candidate| candidate.id == id)
            .and_then(|candidate| candidate.parent);
    }
    false
}

pub(super) fn reconcile_shutdown(state: &DesktopState, transaction: &mut ShutdownTransaction) {
    let live_captures = state
        .captures
        .iter()
        .map(|capture| capture.capture)
        .collect::<BTreeSet<_>>();
    // A stopped stream's final save is tracked by the recording saver. Keep
    // stop bookkeeping only for live stream identities, not a history of
    // everything recorded while a window holds this transaction open.
    transaction
        .asked_captures
        .retain(|capture| live_captures.contains(capture));
    // An action whose target disappeared before its turn is already settled.
    transaction.pending.retain(|operation| match operation {
        ShutdownOperation::CloseWindow { window } => state
            .windows
            .iter()
            .any(|candidate| candidate.id == *window),
        ShutdownOperation::StopCapture { capture } => live_captures.contains(capture),
        ShutdownOperation::QueryParticipants | ShutdownOperation::EndParticipants => true,
    });

    transaction.capacity_exhausted = false;
    let mut queued_captures = transaction
        .pending
        .iter()
        .filter_map(|operation| match operation {
            ShutdownOperation::StopCapture { capture } => Some(*capture),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    for capture in &state.captures {
        let operation = ShutdownOperation::StopCapture {
            capture: capture.capture,
        };
        if !transaction.asked_captures.contains(&capture.capture)
            && queued_captures.insert(capture.capture)
        {
            transaction.pending.push_back(operation);
        }
    }

    let queued_windows = queued_close_windows(&transaction.pending);
    let mut tracked_window_count = transaction.asked_windows.len() + queued_windows.len();
    let mut known = transaction.asked_windows.clone();
    known.extend(queued_windows.iter().copied());
    for window in &state.windows {
        if known.contains(&window.id) || is_shutdown_response_dialog(state, window, &known) {
            continue;
        }
        if tracked_window_count >= MAX_SHUTDOWN_TRACKED_WINDOWS {
            transaction.capacity_exhausted = true;
            continue;
        }
        transaction
            .pending
            .push_back(ShutdownOperation::CloseWindow { window: window.id });
        tracked_window_count += 1;
        known.insert(window.id);
    }

    let participants = &state.application_session_control.participants;
    if transaction.end_sent {
        // Participants still in Query-approved state have not read End yet; only unqueried ones
        // registered after End.
        let all_ending = participants.iter().all(|participant| {
            participant_is(
                participant,
                transaction.transaction,
                ParticipantState::QueryApproved,
            ) || participant_is(
                participant,
                transaction.transaction,
                ParticipantState::EndPending,
            ) || participant_is(
                participant,
                transaction.transaction,
                ParticipantState::EndApproved,
            ) || participant_is(
                participant,
                transaction.transaction,
                ParticipantState::EndRejected,
            )
        });
        if !all_ending {
            // A participant registered after the end phase did not receive a
            // query. Bring the whole bounded group back through Query before
            // asking any of it to end.
            transaction.query_sent = false;
            transaction.end_sent = false;
            transaction.pending.retain(|operation| {
                !matches!(
                    operation,
                    ShutdownOperation::QueryParticipants | ShutdownOperation::EndParticipants
                )
            });
        }
    }
    if !transaction.query_sent
        && !pending_has(&transaction.pending, ShutdownOperation::QueryParticipants)
    {
        transaction
            .pending
            .push_front(ShutdownOperation::QueryParticipants);
    }
    let query_approved = participants.iter().all(|participant| {
        participant_is(
            participant,
            transaction.transaction,
            ParticipantState::QueryApproved,
        )
    });
    let can_end = query_approved
        && logout_inhibitor_count(state) == 0
        && !state.application_session_control.capacity_exhausted;
    if !transaction.end_sent && !can_end {
        // A participant can register after End was queued but before that
        // operation is emitted. Do not let the stale queued operation skip
        // Query for the enlarged participant set.
        transaction
            .pending
            .retain(|operation| !matches!(operation, ShutdownOperation::EndParticipants));
    }
    if transaction.query_sent
        && !transaction.end_sent
        && can_end
        && !pending_has(&transaction.pending, ShutdownOperation::EndParticipants)
    {
        transaction
            .pending
            .push_back(ShutdownOperation::EndParticipants);
    }
}

/// Wait for the recording saver helper to finish moving the file even after the stream ends.
pub(super) fn recording_job_running(state: &DesktopState) -> bool {
    recording_metadata_pending() || !generation_state(state).recording_save.is_empty()
}

pub(super) fn shutdown_transaction_complete(
    state: &DesktopState,
    transaction: &ShutdownTransaction,
) -> bool {
    transaction.end_sent
        && transaction.pending.is_empty()
        && !transaction.capacity_exhausted
        && state.windows.is_empty()
        && state.captures.is_empty()
        && !recording_job_running(state)
        && logout_inhibitor_count(state) == 0
        && !state.application_session_control.capacity_exhausted
        && state
            .application_session_control
            .participants
            .iter()
            .all(|participant| {
                participant_is(
                    participant,
                    transaction.transaction,
                    ParticipantState::EndApproved,
                )
            })
}

/// Takes the next step of the courteous transaction only when the event itself
/// did not already need the broker to do something. Every unfinished step asks
/// for a near wake, so unrelated input is never required to make progress.
pub(super) fn drive_shutdown(state: &mut DesktopState, action: DesktopAction) -> DesktopAction {
    if !matches!(action, DesktopAction::None) {
        return action;
    }
    let mut generation = owned_generation_state(state);
    if let Some(transaction) = generation.cancel_restored_shutdown.take() {
        write_generation_state(state, generation);
        return DesktopAction::SetEndSessionPhase {
            transaction,
            phase: EndSessionPhase::Cancel,
        };
    }
    let Some(ShutdownState::Running(mut transaction)) = generation.shutdown.take() else {
        return DesktopAction::None;
    };
    let directive = requested_session_end_directive(&generation);
    reconcile_shutdown(state, &mut transaction);
    if shutdown_transaction_complete(state, &transaction) {
        // Everything has closed and agreed; the theme's ending scene, if it
        // plays one, runs out before the session is let end.
        if session_end_scene_holds(transaction.transaction) {
            generation.shutdown = Some(ShutdownState::Running(transaction));
            write_generation_state(state, generation);
            return DesktopAction::None;
        }
        generation.shutdown = None;
        generation.session_end_directive = None;
        write_generation_state(state, generation);
        return DesktopAction::SessionDirective { directive };
    }
    let action = match transaction.pending.pop_front() {
        Some(ShutdownOperation::QueryParticipants) => {
            transaction.query_sent = true;
            DesktopAction::SetEndSessionPhase {
                transaction: transaction.transaction,
                phase: EndSessionPhase::Query,
            }
        }
        Some(ShutdownOperation::EndParticipants) => {
            transaction.end_sent = true;
            DesktopAction::SetEndSessionPhase {
                transaction: transaction.transaction,
                phase: EndSessionPhase::End,
            }
        }
        Some(ShutdownOperation::CloseWindow { window }) => {
            transaction.asked_windows.insert(window);
            DesktopAction::RequestWindow {
                window,
                request: WindowRequest::Close,
            }
        }
        Some(ShutdownOperation::StopCapture { capture }) => {
            transaction.asked_captures.insert(capture);
            DesktopAction::StopDesktopCapture { capture }
        }
        None => DesktopAction::None,
    };
    generation.shutdown = Some(ShutdownState::Running(transaction));
    write_generation_state(state, generation);
    action
}

/// Updates the menu's single standing selection to the hovered row so pointer hover, keyboard
/// navigation, Return, and the footer description always agree.
pub(super) fn note_menu_pointer(state: &DesktopState) {
    let Some((_, output)) = open_menu_output(state) else {
        return;
    };
    let Some(layout) = menu_layout(output) else {
        return;
    };
    let standing = layout
        .rows
        .iter()
        .find(|row| row.rectangle.contains(state.pointer));
    if let Some(row) = standing.filter(|row| row.matched != layout.selected) {
        update_menu_session(|session| session.selected = row.matched);
    }
}

/// Scrolls the Start menu list on wheel input over the list.
/// Because the panel is pointer-opaque, ignoring wheel events over the rail or footer never leaks
/// scroll to windows behind it.
pub(super) fn scroll_start_menu(state: &DesktopState, vertical: f64) {
    let Some((_, output)) = open_menu_output(state) else {
        return;
    };
    let Some(layout) = menu_layout(output) else {
        return;
    };
    if !layout.list.contains(state.pointer) {
        return;
    }
    // Positive vertical delta scrolls down; accumulates fractional touchpad deltas in
    // scroll_remainder alongside whole mouse-wheel notches.
    let travel = menu_session().scroll_remainder + vertical * START_SCROLL_ROWS;
    let whole = travel.round();
    update_menu_session(|session| session.scroll_remainder = travel - whole);
    let rows = whole as i64;
    if rows != 0 {
        step_menu_scroll(&layout, rows);
    }
}

pub(super) fn arrow_direction(evdev_code: u32) -> Option<ArrowDirection> {
    match evdev_code {
        LEFT_EVDEV_CODE => Some(ArrowDirection::Left),
        RIGHT_EVDEV_CODE => Some(ArrowDirection::Right),
        UP_EVDEV_CODE => Some(ArrowDirection::Up),
        DOWN_EVDEV_CODE => Some(ArrowDirection::Down),
        _ => None,
    }
}

/// Copies a region of the held Print-key whole-desktop frame to the clipboard in desktop logical
/// coordinates so region, single-screen, or all-screen captures scale cleanly without re-reading
/// clients.
pub(super) fn capture_action(frame: u64, region: Rect) -> DesktopAction {
    let contents = vec![ClipboardContent {
        mime_types: vec![SCREEN_CAPTURE_MIME_TYPE.to_owned()],
        source: ClipboardSource::HeldDesktopRegion {
            frame,
            region,
            format: ClipboardImageFormat::Png,
        },
    }];
    // The broker revalidates every selection and refuses the whole of an
    // invalid one, so an offer that could not be served is never made.
    if validate_clipboard_contents(&contents).is_err() {
        return DesktopAction::None;
    }
    crate::cue::play_event(crate::cue::Event::Screenshot);
    react_to(Happening::Screenshot, Some(region));
    DesktopAction::SetClipboard {
        contents,
        remember: true,
    }
}

/// Copies shell text under all PLAIN_TEXT_MIME_TYPES with clipboard history enabled.
/// Secret fields (lock screen, auth prompts, passphrases) must never use this path, and the broker
/// blocks history retention behind the lock screen.
pub(super) fn copy_text_action(text: String) -> DesktopAction {
    let contents = vec![ClipboardContent {
        mime_types: PLAIN_TEXT_MIME_TYPES
            .iter()
            .map(|mime_type| (*mime_type).to_owned())
            .collect(),
        source: ClipboardSource::Text { text },
    }];
    // The broker revalidates every selection and refuses the whole of an
    // invalid one, so an offer that could not be served is never made.
    if validate_clipboard_contents(&contents).is_err() {
        return DesktopAction::None;
    }
    DesktopAction::SetClipboard {
        contents,
        remember: true,
    }
}

thread_local! {
    /// Monotonic ID for this process's async clipboard paste requests so stale replies are ignored;
    /// sits outside GenerationState because it tracks in-flight reads owned by this process.
    pub(super) static NEXT_CLIPBOARD_REQUEST: Cell<u64> = const { Cell::new(1) };
}

/// Requests an async clipboard read for the menu search field without blocking, keeping the field
/// editable while waiting for the source app's bytes to arrive as a separate event.
pub(super) fn paste_into_menu_query() -> DesktopAction {
    let mime_types: Vec<String> = PLAIN_TEXT_MIME_TYPES
        .iter()
        .chain(std::iter::once(&PICTURE_TEXT_MIME_TYPE))
        .map(|mime_type| (*mime_type).to_owned())
        .collect();
    if validate_clipboard_read(&mime_types).is_err() {
        return DesktopAction::None;
    }
    let request = NEXT_CLIPBOARD_REQUEST.with(|next| {
        let request = next.get();
        next.set(request.wrapping_add(1));
        request
    });
    update_menu_session(|session| session.paste = Some(request));
    DesktopAction::ReadClipboard {
        request,
        mime_types,
    }
}

/// Applies an async clipboard reply only if its request ID matches the latest pending read and the
/// menu is still open.
/// Strips control characters (such as trailing terminal newlines) just like typed input.
pub(super) fn accept_menu_paste(
    state: &DesktopState,
    request: u64,
    content: Option<ClipboardText>,
) {
    if menu_session().paste != Some(request) {
        return;
    }
    update_menu_session(|session| session.paste = None);
    let Some(content) = content else {
        return;
    };
    if open_menu_output(state).is_none() {
        return;
    }
    let room = menu_query_room(&menu_session().editor);
    let pasted: String = content
        .text
        .chars()
        .filter(|character| !character.is_control())
        .take(room)
        .collect();
    if pasted.is_empty() {
        return;
    }
    update_menu_query(|editor| editor.insert_str(&pasted));
}

/// Shows a notice only when image-to-text clipboard conversion yields no text or times out, so
/// silent no-ops do not look like a broken clipboard.
pub(super) fn report_clipboard_conversion(
    state: &mut DesktopState,
    target_mime_type: &str,
    outcome: ClipboardConversionOutcome,
) {
    // This desktop declares one conversion, and it produces text. Checking
    // rather than assuming is what keeps the panel honest if it ever declares
    // another: nothing here would be true of a picture derived from a drawing.
    if target_mime_type != PICTURE_TEXT_MIME_TYPE {
        return;
    }
    let notice = match outcome {
        ClipboardConversionOutcome::Converted => return,
        ClipboardConversionOutcome::Empty => PictureTextNotice::Empty,
        ClipboardConversionOutcome::Failed => PictureTextNotice::Failed,
        ClipboardConversionOutcome::TimedOut => PictureTextNotice::TimedOut,
    };
    show_feedback(state, FeedbackKind::PictureText(notice));
}

pub(super) fn captures_the_screen(action: &DesktopAction) -> bool {
    let DesktopAction::SetClipboard { contents, .. } = action else {
        return false;
    };
    contents.iter().any(|content| {
        matches!(
            content.source,
            ClipboardSource::DesktopRegion { .. } | ClipboardSource::Window { .. }
        )
    })
}
