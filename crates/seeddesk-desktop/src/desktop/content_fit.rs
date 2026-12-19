use super::*;

/// Auto-fullscreens a fixed-picture window at most once per window (and only once it holds keyboard
/// focus on an uncurtained desktop); records app-requested fullscreen too so user un-fullscreening
/// persists across resolution changes and generation reloads.
pub(super) fn settle_fixed_picture_fullscreen(state: &mut DesktopState) {
    let generation = generation_state(state);
    let decided = &generation.fixed_picture_fullscreen;
    let live = state
        .windows
        .iter()
        .map(|window| window.id)
        .collect::<BTreeSet<_>>();
    let mut remembered = decided
        .iter()
        .copied()
        .filter(|id| live.contains(id))
        .collect::<BTreeSet<_>>();
    if !generation.locked() {
        let due = state
            .windows
            .iter()
            .filter(|window| {
                !remembered.contains(&window.id)
                    && window.presentation.shown
                    && state.focused_window == Some(window.id)
                    && fixed_picture_size(window).is_some()
            })
            .map(|window| (window.id, window.presentation.fullscreen))
            .collect::<Vec<_>>();
        for (window, fullscreen) in due {
            if !fullscreen {
                fullscreen_window(state, window);
            }
            remembered.insert(window);
        }
    }
    if &remembered != decided {
        update_generation_state(state, |generation| {
            generation.fixed_picture_fullscreen = remembered;
        });
    }
}
