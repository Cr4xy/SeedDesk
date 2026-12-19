//! Reference windows keep their canonical resources and current family. These
//! flags affect presentation within this session, including generation reloads.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ReferenceWindowSettings {
    pub(super) keep_above: bool,
    pub(super) all_desktops: bool,
}

/// The menu's current values, or no eligible live target. Querying does not
/// activate, restore, move or otherwise change the selected window.
pub(super) fn reference_window_settings(
    state: &DesktopState,
    target: u64,
) -> Option<ReferenceWindowSettings> {
    let generation = generation_state(state);
    if generation.locked()
        || !state
            .windows
            .iter()
            .any(|window| window.id == target && window.mapped)
    {
        return None;
    }
    // Event-time membership settlement already copied the family's policy.
    let membership = generation.desktops.windows.get(&target)?;
    Some(ReferenceWindowSettings {
        keep_above: membership.keep_above,
        all_desktops: membership.all_desktops,
    })
}

fn reference_window_family(state: &DesktopState, target: u64) -> BTreeSet<u64> {
    let root = window_family_root(state, target);
    std::iter::once(root)
        .chain(window_descendants(state, root))
        .filter(|member| window_family_root(state, *member) == root)
        .collect()
}

/// Changes one family's layer, preserving focus, size, minimized state and
/// within-layer order. Enabling the flag grants no keyboard activation.
pub(super) fn set_window_keep_above(state: &mut DesktopState, target: u64, enabled: bool) {
    let Some(current) = reference_window_settings(state, target) else {
        return;
    };
    if current.keep_above == enabled {
        return;
    }
    let family = reference_window_family(state, target);
    update_generation_state(state, |generation| {
        for member in &family {
            if let Some(membership) = generation.desktops.windows.get_mut(member) {
                membership.keep_above = enabled;
            }
        }
    });
    settle_reference_window_stacking(state);
}

/// Shares a family between every desktop without copying a
/// surface or a buffer. Turning sharing off keeps it on the current desktop;
/// minimization remains one deliberate family action on every desktop.
pub(super) fn set_window_all_desktops(state: &mut DesktopState, target: u64, enabled: bool) {
    let Some(current) = reference_window_settings(state, target) else {
        return;
    };
    if current.all_desktops == enabled {
        return;
    }
    if switcher_state(state).is_some() {
        close_switcher(state, SwitcherEnd::Cancel);
    }
    if let Some(peek) = generation_state(state).peek.clone() {
        end_window_peek(state, &peek, true);
    }
    let family = reference_window_family(state, target);
    update_generation_state(state, |generation| {
        // A window taken off every desktop stays on the one its display shows.
        let active =
            u8::try_from(generation.desktop_shown_for(target)).expect("every desktop fits u8");
        for member in &family {
            if let Some(membership) = generation.desktops.windows.get_mut(member) {
                membership.all_desktops = enabled;
                if !enabled {
                    membership.desktop = active;
                }
            }
        }
        if !enabled {
            for (desktop, focus) in generation.desktops.focuses.iter_mut().enumerate() {
                if desktop != usize::from(active)
                    && focus.is_some_and(|window| family.contains(&window))
                {
                    *focus = None;
                }
            }
        }
        // A human action changed which sets these identities belong to.
        generation.switcher = None;
        generation.window_menu = None;
        generation.bar_open = None;
        generation.bar_drag = None;
    });
    settle_virtual_desktops(state);
}

/// Layers: ordinary windows, kept-above reference windows, then focused fullscreen (inactive
/// fullscreen loses priority so switching exposes the selected window).
/// Run only on stacking/presentation changes, never on a clock or paint; leaves the stack untouched
/// if no reference layer exists.
pub(super) fn settle_reference_window_stacking(state: &mut DesktopState) {
    let generation = generation_state(state);
    if !generation
        .desktops
        .windows
        .values()
        .any(|membership| membership.keep_above)
    {
        return;
    }
    let fullscreen = state
        .focused_window
        .filter(|focused| !generation.locked() && window_is_shown(state, *focused))
        .map(|focused| window_family_root(state, focused))
        .filter(|root| {
            state.windows.iter().any(|window| {
                window.mapped
                    && window.presentation.shown
                    && window.presentation.fullscreen
                    && window_family_root(state, window.id) == *root
            })
        });
    let layers = state
        .windows
        .iter()
        .map(|window| {
            let root = window_family_root(state, window.id);
            let layer = if fullscreen == Some(root) {
                2
            } else if generation
                .desktops
                .windows
                .get(&root)
                .is_some_and(|membership| membership.keep_above)
            {
                1
            } else {
                0
            };
            (window.id, layer)
        })
        .collect::<BTreeMap<_, _>>();
    if state
        .windows
        .windows(2)
        .any(|pair| layers[&pair[0].id] > layers[&pair[1].id])
    {
        state.windows.sort_by_key(|window| layers[&window.id]);
    }
}
