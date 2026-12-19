//! Destination exposure while the person holds a real native file drag.
//! This changes window policy only: the source, offer, grant and final drop
//! remain the data-device grab's, and no hover manufactures a press or drop.
use super::*;
use seeddesk_core::desktop_protocol::DesktopDragId;

pub(super) const TASK_DRAG_DWELL_MICROS: u64 = 500_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TaskDragTarget {
    pub(super) window: u64,
    pub(super) deadline_micros: u64,
}

/// Strip hover state: absent when ineligible, pending with exact target/deadline, or exposed after
/// bringing a window forward. Never infers async loading or transfer results, which belong to the
/// receiving app.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TaskDragHover {
    pub(super) drag: DesktopDragId,
    pub(super) pending: Option<TaskDragTarget>,
    pub(super) exposed: Option<u64>,
}

/// Read only exact existing targets. A gap, ended slot, group chip or pinned
/// launcher cannot stand in for an exact running window. Groups choose their
/// destination through the existing individual window rows.
fn task_drag_target(state: &DesktopState) -> Option<u64> {
    let target = window_list_row_at(state).or_else(|| {
        let (output, _) = bar_at_pointer(state)?;
        displayed_window_buttons(state, output)
            .into_iter()
            .find(|chip| chip.available && chip.hitbox().contains(state.pointer))
            .filter(|chip| chip.entry.windows.len() == 1)
            .and_then(|chip| chip.entry.windows.first().copied())
    })?;
    let active = windows_on_active_desktop(state);
    state
        .windows
        .iter()
        .any(|window| window.id == target && window.mapped && active.contains(&target))
        .then_some(target)
}

pub(super) fn settle_task_drag_hover(state: &mut DesktopState) -> bool {
    let now = seeddesk_core::clock::behaviour_monotonic().as_micros();
    let now = u64::try_from(now).unwrap_or(u64::MAX);
    settle_task_drag_hover_at(state, now)
}

/// Return whether the drag owns peek policy. Use one absolute behaviour-clock
/// deadline, so unrelated earlier wake-ups and coalesced target changes cannot
/// spend another target's dwell time. Tests supply time directly.
pub(super) fn settle_task_drag_hover_at(state: &mut DesktopState, now: u64) -> bool {
    let generation = generation_state(state);
    let eligible = state.active_drag.filter(|drag| {
        drag.native_files
            && !generation.locked()
            && generation.drag.is_none()
            && generation.resize.is_none()
    });
    let Some(drag) = eligible else {
        if generation.task_drag_hover.is_some() {
            update_generation_state(state, |generation| generation.task_drag_hover = None);
        }
        return false;
    };
    // Retire any ordinary peek before committing a destination. Its old
    // withheld set must never hide the chosen window on leaving the row.
    if let Some(peek) = generation.peek.clone() {
        end_window_peek(state, &peek, true);
    }
    let mut hover = generation_state(state)
        .task_drag_hover
        .filter(|hover| hover.drag == drag.id)
        .unwrap_or(TaskDragHover {
            drag: drag.id,
            pending: None,
            exposed: None,
        });
    let active = windows_on_active_desktop(state);
    hover.exposed = hover.exposed.filter(|id| {
        state
            .windows
            .iter()
            .any(|window| window.id == *id && window.mapped && active.contains(id))
    });
    let wanted = task_drag_target(state);
    hover.pending = match wanted {
        Some(window) if hover.exposed != Some(window) => Some(
            hover
                .pending
                .filter(|pending| pending.window == window)
                .unwrap_or(TaskDragTarget {
                    window,
                    deadline_micros: now.saturating_add(TASK_DRAG_DWELL_MICROS),
                }),
        ),
        _ => None,
    };
    if let Some(pending) = hover.pending {
        if now >= pending.deadline_micros {
            // The target was reconfirmed against the live canonical windows
            // above. This is an ordinary deliberate restore/focus action,
            // rather than a temporary show-one peek.
            restore_window(state, pending.window);
            hover.exposed = Some(pending.window);
            hover.pending = None;
        } else {
            request_wake(
                state,
                (pending.deadline_micros - now).max(MIN_DESKTOP_WAKE_MICROS),
            );
        }
    }
    if generation_state(state).task_drag_hover != Some(hover) {
        update_generation_state(state, |generation| generation.task_drag_hover = Some(hover));
    }
    true
}

/// Moves keyboard focus and raises `target` after a real data-device drop was
/// accepted by that canonical window.
///
/// Protected or modal shell surfaces, active window carries/resizes, open
/// launcher/switcher overlays, shell keyboard focus, newer drags, and
/// non-focusable or hidden windows keep focus untouched.
pub(super) fn focus_drag_drop_target(state: &mut DesktopState, target: u64) {
    if state.active_drag.is_some() {
        return;
    }
    let route = InteractionRoute::of(state);
    if route.keyboard() != InteractionOwner::Shell || route.pointer() != InteractionOwner::Shell {
        return;
    }
    let generation = generation_state(state);
    if generation.drag.is_some()
        || generation.resize.is_some()
        || generation.switcher.is_some()
        || generation.shell_focus.is_some()
        || open_menu_output(state).is_some()
        || desktop_rename_has_keys(state)
        || generation
            .desktops
            .windows
            .get(&target)
            .is_some_and(|_| !generation.window_on_shown_desktop(target))
    {
        return;
    }
    let accepts_focus = state.windows.iter().any(|window| {
        window.id == target
            && window.mapped
            && window.presentation.shown
            && window.presentation.pointer_input == WindowPointerInput::Application
    });
    if !accepts_focus || is_camera_inset(state, target) {
        return;
    }
    if let Some(peek) = generation.peek.clone() {
        end_window_peek(state, &peek, false);
    }
    focus_and_raise(state, target);
}
