use super::*;

// Wayland clients run their own repeat timers against the broker's keymap schedule, but this
// generation has no event loop or clock. For shell-drawn fields, we remember the held key, request
// broker wake-ups, and replay it only where its press was answered.

/// Repeat schedule announced to Wayland clients and used by shell-drawn fields; kept here rather
/// than in the shared protocol or stable broker so changing or disabling repeat only needs a
/// generation reload.
pub(super) const DESKTOP_KEY_REPEAT_POLICY: KeyRepeatPolicy = KeyRepeatPolicy::Enabled {
    delay_millis: 600,
    rate_hz: 25,
};

#[cfg(test)]
pub(super) fn desktop_key_repeat_schedule() -> Option<KeyRepeatSchedule> {
    key_repeat_schedule(DESKTOP_KEY_REPEAT_POLICY)
        .expect("the desktop key-repeat declaration must stay valid")
}

/// Caps repetitions delivered per wake-up: if the loop delivers a wake-up late, excess owed repeats
/// are dropped rather than dumping a burst of characters into a field at once.
pub(super) const MAX_KEY_REPEATS_PER_WAKE: usize = 8;

/// Shell target where a held key is repeating, fixed at press time rather than re-resolved per
/// repeat so dismissing a menu with the pointer while a key is held cannot leak repeats into an
/// underlying lock screen passphrase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RepeatPlace {
    Menu,
    LockScreen,
    Authentication,
    /// The name being typed on one desktop entry's own tile.
    Rename,
    Launcher,
    /// Held volume key (not a text field, but intentionally held); repeats wherever pressed,
    /// including on a locked screen.
    Volume,
    /// An arrow moving a window's edge in resize mode.
    WindowResize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct HeldKey {
    pub(super) key: KeyPress,
    pub(super) place: RepeatPlace,
    pub(super) until_micros: u64,
    pub(super) interval_micros: u64,
    /// Monotonic timestamp to cap broker wake elapsed_micros, which may include pre-press time from
    /// an earlier pending wake.
    pub(super) measured_at: Instant,
}

impl HeldKey {
    pub(super) fn held_micros(&self, now: Instant) -> u64 {
        u64::try_from(now.saturating_duration_since(self.measured_at).as_micros())
            .unwrap_or(u64::MAX)
    }
}

thread_local! {
    /// Last-reported keyboard modifiers (updated on every key in either direction, including
    /// broker-owned keys), because pointer presses carry no modifiers and need this so Shift-click
    /// extends a selection.
    pub(super) static HELD_MODIFIERS: Cell<ShortcutModifiers> = const {
        Cell::new(ShortcutModifiers {
            ctrl: false,
            alt: false,
            shift: false,
            logo: false,
        })
    };
    /// Held shell-field key, deliberately kept outside `GenerationState` (like menu query and lock
    /// passphrase): a generation reload drops the repeat so stale holds are not carried across,
    /// while the eventual release still arrives.
    pub(super) static HELD_KEY: RefCell<Option<HeldKey>> = const { RefCell::new(None) };
    /// Test-only pinned keyboard clock so simulated wake-up durations match how long a key has been
    /// held; never set outside tests, which always read the real clock.
    #[cfg(test)]
    pub(super) static FIXED_KEYBOARD_CLOCK: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Monotonic clock for key-hold duration: lives on the process because serialized state cannot
/// carry it and broker wake-ups measure wake-up runs rather than key holds. Tests freeze it at
/// first read unless the harness advances behaviour time.
pub(super) fn keyboard_now() -> Instant {
    #[cfg(test)]
    {
        FIXED_KEYBOARD_CLOCK.with(|held| {
            held_keyboard_reading(
                held,
                seeddesk_core::clock::behaviour(),
                seeddesk_core::clock::behaviour_is_real(),
            )
        })
    }
    #[cfg(not(test))]
    seeddesk_core::clock::behaviour()
}

/// Resolves test keyboard time: real behaviour time is pinned at first read so test load never
/// causes timing-dependent flips, while an advancing harness clock moves keyboard time along with
/// it.
#[cfg(test)]
pub(super) fn held_keyboard_reading(
    held: &Cell<Option<Instant>>,
    behaviour: Instant,
    behaviour_is_real: bool,
) -> Instant {
    if let Some(fixed) = held.get() {
        return fixed;
    }
    if behaviour_is_real {
        held.set(Some(behaviour));
    }
    behaviour
}

#[cfg(test)]
pub(super) fn fix_keyboard_clock(at: Instant) {
    FIXED_KEYBOARD_CLOCK.with(|clock| clock.set(Some(at)));
}

#[cfg(test)]
pub(super) fn fixed_keyboard_clock() -> Instant {
    keyboard_now()
}

pub(super) fn held_key() -> Option<HeldKey> {
    HELD_KEY.with(|held| *held.borrow())
}

pub(super) fn held_modifiers() -> ShortcutModifiers {
    HELD_MODIFIERS.with(Cell::get)
}

pub(super) fn track_held_modifiers(key: KeyPress) {
    HELD_MODIFIERS.with(|modifiers| modifiers.set(key.modifiers));
}

pub(super) fn set_held_key(held: Option<HeldKey>) {
    HELD_KEY.with(|current| *current.borrow_mut() = held);
}

/// Whether a held key repeats: navigation, editing, and character keys repeat, whereas one-shot
/// commit keys (Escape, Return, Tab) and modifiers do not.
pub(super) fn key_repeats(key: KeyPress) -> bool {
    match key.evdev_code {
        BACKSPACE_EVDEV_CODE | DELETE_EVDEV_CODE | LEFT_EVDEV_CODE | RIGHT_EVDEV_CODE
        | UP_EVDEV_CODE | DOWN_EVDEV_CODE | PAGE_UP_EVDEV_CODE | PAGE_DOWN_EVDEV_CODE => true,
        // Volume steps repeat when held, but Mute is deliberately one-shot so holding it does not
        // toggle repeatedly.
        VOLUME_UP_EVDEV_CODE | VOLUME_DOWN_EVDEV_CODE => true,
        MUTE_EVDEV_CODE => false,
        ESCAPE_EVDEV_CODE | RETURN_EVDEV_CODE | KEYPAD_ENTER_EVDEV_CODE | TAB_EVDEV_CODE => false,
        _ => key.text.is_some_and(|character| !character.is_control()),
    }
}

/// Only the most recently pressed key can repeat: any new key press cancels the current repeat
/// before field dispatch, whereas a release stops the repeat only if it matches the held key (so
/// releasing Shift keeps a held letter repeating).
pub(super) fn track_held_key(key: KeyPress) {
    match key.state {
        ShortcutKeyState::Pressed => set_held_key(None),
        ShortcutKeyState::Released => {
            if held_key().is_some_and(|held| held.key.evdev_code == key.evdev_code) {
                set_held_key(None);
            }
        }
    }
}

/// Starts repeat only when a shell field consumes the key, never for global shortcuts (e.g.,
/// Super+Q must not repeat and spawn terminals at 25 Hz).
pub(super) fn hold_key_for_repeat(
    place: RepeatPlace,
    key: KeyPress,
    schedule: Option<KeyRepeatSchedule>,
) {
    if key.state != ShortcutKeyState::Pressed || key.broker_owned || !key_repeats(key) {
        return;
    }
    let Some(schedule) = schedule else {
        return;
    };
    set_held_key(Some(HeldKey {
        key,
        place,
        until_micros: schedule.delay_micros,
        interval_micros: schedule.interval_micros,
        measured_at: keyboard_now(),
    }));
}

/// Re-dispatches the held key strictly to `held.place` (never another field or global shortcuts);
/// if that route no longer permits it (e.g., menu dismissed by pointer), repeat stops immediately.
pub(super) fn repeat_held_key(state: &mut DesktopState, held: HeldKey) -> Option<DesktopAction> {
    if !InteractionRoute::of(state).permits_repeat(state, held.place) {
        return None;
    }
    let locked = generation_state(state).locked();
    match held.place {
        RepeatPlace::LockScreen if locked => Some(handle_lock_key(state, held.key).0),
        RepeatPlace::Authentication
            if !locked && generation_state(state).authentication.is_some() =>
        {
            handle_polkit_key(state, held.key).map(|(action, _)| action)
        }
        RepeatPlace::Menu if !locked && open_menu_output(state).is_some() => {
            handle_start_menu_key(state, held.key).map(|(action, _)| action)
        }
        RepeatPlace::Launcher if !locked && launcher_name_field(state).is_some() => {
            Some(launcher_consent_key(state, held.key))
        }
        RepeatPlace::Rename if !locked && desktop_rename_has_keys(state) => {
            handle_desktop_rename_key(state, held.key).map(|(action, _)| action)
        }
        // Pass None for schedule so repeating does not restart the initial repeat delay on each
        // step.
        RepeatPlace::Volume => handle_volume_key(state, held.key, None).map(|(action, _)| action),
        RepeatPlace::WindowResize if !locked => repeat_keyboard_resize_key(state, held.key),
        _ => None,
    }
}

/// Advances key repeat by the lesser of elapsed wake time and actual hold duration: broker wake-ups
/// measure from the start of a shared wake-up run (so a key pressed during a pending wake includes
/// prior time), and unseen session time is never credited beyond what the broker reports.
pub(super) fn advance_key_repeat(state: &mut DesktopState, elapsed_micros: u64) -> DesktopAction {
    let now = keyboard_now();
    let mut action = DesktopAction::None;
    let mut owed = held_key().map_or(0, |held| elapsed_micros.min(held.held_micros(now)));
    for _ in 0..MAX_KEY_REPEATS_PER_WAKE {
        let Some(held) = held_key() else {
            return action;
        };
        if owed < held.until_micros {
            break;
        }
        owed -= held.until_micros;
        let Some(answered) = repeat_held_key(state, held) else {
            set_held_key(None);
            return action;
        };
        if !matches!(answered, DesktopAction::None) {
            action = answered;
        }
        set_held_key(Some(HeldKey {
            until_micros: held.interval_micros,
            ..held
        }));
    }
    if let Some(held) = held_key() {
        set_held_key(Some(HeldKey {
            // Excess owed time past `MAX_KEY_REPEATS_PER_WAKE` is treated as loop lateness and
            // dropped, resetting the next repeat to a full interval from now.
            until_micros: held
                .until_micros
                .checked_sub(owed)
                .unwrap_or(held.interval_micros),
            measured_at: now,
            ..held
        }));
    }
    action
}

/// Called on every composition to schedule the next repeat wake-up, so releasing a key stops wake
/// round-trips immediately.
pub(super) fn settle_key_repeat(state: &mut DesktopState) {
    if let Some(held) = held_key() {
        if InteractionRoute::of(state).permits_repeat(state, held.place) {
            request_wake(state, held.until_micros.max(MIN_DESKTOP_WAKE_MICROS));
        } else {
            // Every request composes its resulting scene. Retire ownership now,
            // so reopening this same kind of field cannot revive the old hold.
            set_held_key(None);
        }
    }
}

/// Keys consumed by the open Start menu must not reach the focused window underneath, while
/// unhandled keys pass through untouched so global desktop shortcuts still work while the menu is
/// open.
pub(super) fn desktop_text_field_command(key: KeyPress) -> Option<TextFieldCommand> {
    let field_key = match key.evdev_code {
        BACKSPACE_EVDEV_CODE => TextFieldKey::Backspace,
        DELETE_EVDEV_CODE => TextFieldKey::Delete,
        LEFT_EVDEV_CODE => TextFieldKey::Left,
        RIGHT_EVDEV_CODE => TextFieldKey::Right,
        HOME_EVDEV_CODE => TextFieldKey::Home,
        END_EVDEV_CODE => TextFieldKey::End,
        SELECT_ALL_EVDEV_CODE => TextFieldKey::SelectAll,
        COPY_EVDEV_CODE => TextFieldKey::Copy,
        CUT_EVDEV_CODE => TextFieldKey::Cut,
        PASTE_EVDEV_CODE => TextFieldKey::Paste,
        CLEAR_LINE_EVDEV_CODE => TextFieldKey::Clear,
        _ => return None,
    };
    text_field_command(
        field_key,
        TextFieldModifiers {
            shift: key.modifiers.shift,
            control: key.modifiers.ctrl,
            alt: key.modifiers.alt,
            logo: key.modifiers.logo,
        },
    )
}

pub(super) fn handle_start_menu_key(
    state: &mut DesktopState,
    key: KeyPress,
) -> Option<(DesktopAction, bool)> {
    let modifiers = key.modifiers;
    let chorded = modifiers.ctrl || modifiers.alt || modifiers.logo;
    /// Consumed by the menu without requesting a broker action, suppressing delivery to the focused
    /// window.
    const TAKEN: Option<(DesktopAction, bool)> = Some((DesktopAction::None, true));
    // Under the Clipboard filter, Delete forgets the standing clipboard item once nothing remains
    // after the caret (Shift+Delete always forgets it); see `clipboard_menu_delete`.
    if key.evdev_code == DELETE_EVDEV_CODE && !chorded {
        sync_clipboard_menu_rows(state);
        if let Some(action) = clipboard_menu_delete(state, modifiers.shift) {
            return Some((action, true));
        }
    }
    if let Some(command) = desktop_text_field_command(key) {
        match command {
            TextFieldCommand::Edit(edit)
                if !matches!(
                    edit,
                    TextFieldEdit::Start { .. } | TextFieldEdit::End { .. }
                ) || modifiers.ctrl
                    || !menu_session().query().is_empty() =>
            {
                cancel_shell_composition();
                if edit.changes_text() {
                    update_menu_query(|editor| editor.apply(edit));
                } else if let TextFieldEdit::Move {
                    direction,
                    word: false,
                    extend,
                } = edit
                {
                    let session = menu_session();
                    if let Some((_, output)) = open_menu_output(state) {
                        if let Some(layout) = menu_layout(output) {
                            let caret = menu_text_visual_move(
                                &layout,
                                &session.editor,
                                direction == seeddesk_ui::text_edit::TextDirection::Forward,
                                extend,
                            );
                            move_menu_caret(|editor| editor.place_caret_position(caret, extend));
                        }
                    }
                } else {
                    move_menu_caret(|editor| editor.apply(edit));
                }
                return TAKEN;
            }
            TextFieldCommand::Copy | TextFieldCommand::Cut => {
                // With no selection, this short single-line field copies its
                // whole value. Cut is the same copy followed by its erasure.
                let session = menu_session();
                let copied = session
                    .editor
                    .selected_text()
                    .unwrap_or_else(|| session.query())
                    .to_owned();
                if copied.is_empty() {
                    return TAKEN;
                }
                if command == TextFieldCommand::Cut {
                    cancel_shell_composition();
                    update_menu_query(|editor| {
                        if !editor.delete_selection() {
                            editor.clear();
                        }
                    });
                }
                return Some((copy_text_action(copied), true));
            }
            TextFieldCommand::Paste => {
                cancel_shell_composition();
                return Some((paste_into_menu_query(), true));
            }
            TextFieldCommand::Undo | TextFieldCommand::Redo => return TAKEN,
            // Bare Home and End walk an unfiltered list below. Ctrl still
            // means the field's boundaries, even while it is empty.
            TextFieldCommand::Edit(_) => {}
        }
    }
    if chorded {
        return None;
    }
    let (output_index, output) = open_menu_output(state)?;
    let (catalog, items) = menu_list();
    let layout = menu_layout_of(output, &items, &menu_session());
    match key.evdev_code {
        ESCAPE_EVDEV_CODE => {
            update_generation_state(state, |generation| generation.menu_output = None);
            return TAKEN;
        }
        RETURN_EVDEV_CODE | KEYPAD_ENTER_EVDEV_CODE => {
            let activated = layout
                .as_ref()
                .and_then(MenuLayout::selected_item)
                .map(|item| items[item].action);
            if menu_catalog_settle_wait().is_some() && activated.is_none_or(menu_action_pending) {
                defer_menu_activation(output_index, activated, &catalog);
                return TAKEN;
            }
            // A query nothing answers has nothing to start, and the menu stays
            // open on it rather than closing on a keystroke that did nothing.
            let Some(action) = activated else {
                return TAKEN;
            };
            return Some((activate_menu_action(state, action, output, &catalog), true));
        }
        TAB_EVDEV_CODE => {
            step_menu_filter(&items, modifiers.shift);
            return TAKEN;
        }
        _ => {}
    }
    // When the search field is empty (non-empty Home/End are already handled as caret moves above),
    // Home/End navigate to the ends of the menu list instead.
    if let Some(layout) = layout.as_ref() {
        let step = match key.evdev_code {
            UP_EVDEV_CODE => Some(-1),
            DOWN_EVDEV_CODE => Some(1),
            PAGE_UP_EVDEV_CODE => Some(-page_step(layout)),
            PAGE_DOWN_EVDEV_CODE => Some(page_step(layout)),
            // Whole-list moves are stated as a step past either end, so one
            // clamp settles them and the list scrolls to them the same way.
            HOME_EVDEV_CODE => Some(i64::MIN / 2),
            END_EVDEV_CODE => Some(i64::MAX / 2),
            _ => None,
        };
        if let Some(step) = step {
            step_menu_selection(layout, step);
            return TAKEN;
        }
    }
    let typed = key.text.filter(|character| !character.is_control())?;
    cancel_shell_composition();
    update_menu_query(|editor| {
        if menu_query_room(editor) > 0 {
            editor.insert(typed);
        }
    });
    TAKEN
}

/// Steps the rail to the next heading, or the previous one under Shift,
/// wrapping at both ends so the whole rail is reachable from the keyboard.
pub(super) fn step_menu_filter(items: &[MenuItem], backwards: bool) {
    let filters = menu_rail_filters(items);
    let session = menu_session();
    let standing = filters
        .iter()
        .position(|filter| *filter == session.filter)
        .unwrap_or(0);
    let count = filters.len();
    let next = if backwards {
        (standing + count - 1) % count
    } else {
        (standing + 1) % count
    };
    update_menu_session(|session| {
        session.filter = filters[next];
        session.first = 0;
        session.selected = 0;
    });
}

/// Tracks a bare Super tap, which is indistinguishable from Super+<key> until release: arms on a
/// bare Super press and is cancelled by any other key (including broker-owned keys), pointer press,
/// or generation reload.
pub(super) fn super_tapped(state: &mut DesktopState, key: KeyPress) -> bool {
    let armed = generation_state(state).super_tap;
    let is_super = matches!(
        key.evdev_code,
        LEFT_SUPER_EVDEV_CODE | RIGHT_SUPER_EVDEV_CODE
    );
    // Super with another modifier held is part of a chord, not a tap; broker-owned keys are already
    // handled elsewhere and can only cancel an armed tap.
    let starts = is_super
        && key.state == ShortcutKeyState::Pressed
        && !key.broker_owned
        && !key.modifiers.ctrl
        && !key.modifiers.alt
        && !key.modifiers.shift;
    if starts != armed {
        update_generation_state(state, |generation| generation.super_tap = starts);
    }
    // With sticky keys on, a lone Super is what makes Super sticky for the
    // next key, so it opens nothing of its own.
    armed
        && is_super
        && key.state == ShortcutKeyState::Released
        && !persistent_state(state).sticky_keys
}
