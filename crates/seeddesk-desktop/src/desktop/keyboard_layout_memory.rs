//! Opt-in per-window layout choices for this login only (only the mode is persisted). Lives in
//! generation state so reloads preserve live windows' choices while closed windows are pruned.
use super::*;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum KeyboardLayoutMode {
    #[default]
    Global,
    PerWindow,
}

/// Settings can distinguish waiting for native confirmation from a refusal.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum KeyboardLayoutMemoryStatus {
    #[default]
    Global,
    Ready,
    NoKeyboard,
    NoFocus,
    Protected,
    Applying,
    Rejected,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct AcceptedLayoutMap {
    policy: KeyboardPolicy,
    epoch: u64,
    groups: u32,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct KeyboardGroupSelection {
    pub(super) window: u64,
    pub(super) epoch: u64,
    pub(super) group: u32,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct KeyboardLayoutMemory {
    accepted_map: Option<AcceptedLayoutMap>,
    groups: BTreeMap<u64, u32>,
    focus: Option<u64>,
    observed_group: Option<u32>,
    pending: Option<KeyboardGroupSelection>,
    pub(super) status: KeyboardLayoutMemoryStatus,
}

/// Captured from the broker's input state before generation policy changes
/// focus. A generation's requested focus is not an accepted canonical focus.
pub(super) struct KeyboardLayoutObservation {
    pub(super) keyboard: seeddesk_core::desktop_protocol::DesktopKeyboard,
    pub(super) focus: Option<u64>,
    pub(super) live: BTreeSet<u64>,
    pub(super) protected: bool,
}

fn keyboard_layout_input_protected(state: &DesktopState) -> bool {
    // Regional indicators can use the modal drawing plane while the native
    // window still owns keyboard input. A visible switcher defers its layout.
    state.power.lock_required
        || InteractionRoute::of(state).keyboard() != InteractionOwner::Shell
        || switcher_panel(state).is_some()
}

impl KeyboardLayoutObservation {
    pub(super) fn of(state: &DesktopState) -> Self {
        Self {
            keyboard: state.keyboard.clone(),
            focus: state.focused_window,
            live: state.windows.iter().map(|window| window.id).collect(),
            protected: keyboard_layout_input_protected(state),
        }
    }
}

impl KeyboardLayoutMemory {
    /// Reconcile only accepted facts. `feedback` denotes the native answer to
    /// a group request (KeyboardChanged), never an arbitrary timer or key.
    pub(super) fn observe(
        &mut self,
        mode: KeyboardLayoutMode,
        observation: &KeyboardLayoutObservation,
        feedback: bool,
    ) -> Option<KeyboardGroupSelection> {
        use KeyboardLayoutMemoryStatus as Status;
        if mode == KeyboardLayoutMode::Global {
            *self = Self::default();
            return None;
        }
        self.groups
            .retain(|window, _| observation.live.contains(window));
        if observation.protected {
            // A lock/recovery keyboard must never become a window's choice.
            self.focus = None;
            self.observed_group = None;
            self.pending = None;
            self.status = Status::Protected;
            return None;
        }
        let keyboard = &observation.keyboard;
        let Some(policy) = &keyboard.policy else {
            *self = Self {
                status: Status::NoKeyboard,
                ..Self::default()
            };
            return None;
        };
        if keyboard.group_count == 0 || keyboard.group >= keyboard.group_count {
            *self = Self {
                status: Status::NoKeyboard,
                ..Self::default()
            };
            return None;
        }
        let accepted_map = AcceptedLayoutMap {
            policy: policy.clone(),
            epoch: keyboard.map_epoch,
            groups: keyboard.group_count,
        };
        if self.accepted_map.as_ref() != Some(&accepted_map) {
            // Identical group numbers on another accepted map/device epoch do
            // not identify the same layout. Never infer this from preferences.
            *self = Self {
                accepted_map: Some(accepted_map),
                ..Self::default()
            };
        }
        self.groups.retain(|_, group| *group < keyboard.group_count);
        let focus = observation
            .focus
            .filter(|window| observation.live.contains(window));
        let Some(window) = focus else {
            self.focus = None;
            self.observed_group = None;
            self.pending = None;
            self.status = Status::NoFocus;
            return None;
        };
        if let Some(pending) = self.pending {
            if pending.window == window && keyboard.group == pending.group {
                self.focus = focus;
                self.pending = None;
                self.observed_group = Some(keyboard.group);
                self.status = Status::Ready;
                return None;
            }
            if feedback {
                // The intended focus or native group was refused. Neither
                // becomes an accepted fact merely because we requested it.
                self.focus = focus;
                self.pending = None;
                self.observed_group = Some(keyboard.group);
                self.status = Status::Rejected;
                return None;
            }
            if pending.window == window || self.focus == focus {
                return None;
            }
            self.pending = None;
        }
        if self.focus != focus {
            self.focus = focus;
            self.observed_group = Some(keyboard.group);
            self.pending = None;
            // A window without a choice inherits the current layout. There
            // is no per-application identity or previous-login lookup.
            let group = *self.groups.entry(window).or_insert(keyboard.group);
            if group != keyboard.group {
                let selection = KeyboardGroupSelection {
                    window,
                    epoch: keyboard.epoch,
                    group,
                };
                self.pending = Some(selection);
                self.status = Status::Applying;
                return Some(selection);
            }
            self.status = Status::Ready;
        } else if self.observed_group != Some(keyboard.group) {
            self.groups.insert(window, keyboard.group);
            self.observed_group = Some(keyboard.group);
            self.status = Status::Ready;
        }
        None
    }
}

pub(super) fn keyboard_layout_mode(state: &DesktopState) -> KeyboardLayoutMode {
    persistent_state(state).keyboard_layout_mode
}

/// Run only at canonical keyboard/focus/lifecycle reconciliation, with an
/// observation taken before any generation focus mutation. No clock wakeup,
/// preference write or keymap rebuild belongs to this policy.
pub(super) fn settle_keyboard_layout_memory(
    state: &mut DesktopState,
    mut observation: KeyboardLayoutObservation,
    feedback: bool,
) -> DesktopAction {
    let mode = keyboard_layout_mode(state);
    let held = generation_state(state);
    if mode == KeyboardLayoutMode::Global
        && held.keyboard_layout_memory == KeyboardLayoutMemory::default()
    {
        return DesktopAction::None;
    }
    let protected_now = keyboard_layout_input_protected(state);
    if observation.protected && !protected_now {
        // The key that dismisses a protected surface must restore a saved
        // group before the next text key. Its old group belongs to the
        // protected surface, so do not learn it for the returning window.
        observation.focus = None;
    }
    observation.protected = protected_now;
    let mut memory = held.keyboard_layout_memory.clone();
    let mut selection = memory.observe(mode, &observation, feedback);
    if mode == KeyboardLayoutMode::PerWindow && state.focused_window != observation.focus {
        // Propose remembered group for newly requested focus before queued text keys, without
        // recording focus as accepted until native adoption.
        memory.pending = None;
        selection = None;
        if !observation.protected {
            if let Some((window, group)) = state
                .focused_window
                .and_then(|window| observation.live.contains(&window).then_some(window))
                .and_then(|window| memory.groups.get(&window).map(|group| (window, *group)))
            {
                if group != observation.keyboard.group && group < observation.keyboard.group_count {
                    let proposed = KeyboardGroupSelection {
                        window,
                        epoch: observation.keyboard.epoch,
                        group,
                    };
                    memory.pending = Some(proposed);
                    memory.status = KeyboardLayoutMemoryStatus::Applying;
                    selection = Some(proposed);
                }
            }
        }
    }
    if memory != held.keyboard_layout_memory {
        update_generation_state(state, |generation| {
            generation.keyboard_layout_memory = memory
        });
    }
    selection.map_or(DesktopAction::None, |selection| {
        DesktopAction::SetKeyboardGroup {
            window: selection.window,
            epoch: selection.epoch,
            group: selection.group,
        }
    })
}

pub(super) fn restore_keyboard_layout_memory(state: &mut DesktopState) {
    let observation = KeyboardLayoutObservation::of(state);
    let mode = keyboard_layout_mode(state);
    let held = generation_state(state);
    let mut memory = held.keyboard_layout_memory.clone();
    if memory.observe(mode, &observation, true).is_some() {
        // Restore declares a keyboard but carries no native group action.
        // Reconcile the same accepted focus again on the first ordinary event.
        memory.focus = None;
        memory.observed_group = None;
        memory.pending = None;
        memory.status = KeyboardLayoutMemoryStatus::NoFocus;
    }
    if memory != held.keyboard_layout_memory {
        update_generation_state(state, |generation| {
            generation.keyboard_layout_memory = memory
        });
    }
}

/// An entirely global session allocates no window-ID observation set.
pub(super) fn observe_keyboard_layout_memory(
    state: &DesktopState,
) -> Option<KeyboardLayoutObservation> {
    if keyboard_layout_mode(state) == KeyboardLayoutMode::PerWindow {
        Some(KeyboardLayoutObservation::of(state))
    } else if generation_state(state).keyboard_layout_memory != KeyboardLayoutMemory::default() {
        Some(KeyboardLayoutObservation {
            keyboard: seeddesk_core::desktop_protocol::DesktopKeyboard::default(),
            focus: None,
            live: BTreeSet::new(),
            protected: false,
        })
    } else {
        None
    }
}
