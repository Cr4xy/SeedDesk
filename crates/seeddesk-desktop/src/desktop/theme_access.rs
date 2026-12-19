//! Broker decisions for declarative desktop effects. The catalogue can
//! describe an operation. Only a matching broker observation enables it.
use super::{
    generation_state, shown_text, window_extent, DesktopState, DesktopWindow, Rect, ScenePlane,
    WindowPointerInput,
};
use seeddesk_core::{desktop_protocol::DesktopThemeAccess, digest::sha256};
use seeddesk_ui::appearance::{self as visual, theme};
use std::{
    cell::RefCell,
    sync::{Arc, Weak},
};

pub(super) use seeddesk_core::desktop_protocol::DesktopThemeOperation as Operation;
pub(super) type Access = Option<Arc<DesktopThemeAccess>>;

struct Checked {
    theme: Weak<theme::Theme>,
    catalogue: Weak<theme::repository::AvailableThemes>,
    access: Arc<DesktopThemeAccess>,
    matches: bool,
}

thread_local! {
    // An adoption replaces an Arc. Never hash files, serialize a request
    // or compare an entire theme again on every motion frame. Weak
    // references let retired catalogues and previews drop immediately.
    static CHECKED: RefCell<Option<Checked>> = const { RefCell::new(None) };
}

fn identity(entry: &theme::repository::AvailableTheme) -> Option<[u8; 32]> {
    if entry.repository.is_some() {
        let request = entry.request.as_ref()?;
        Some(sha256(&serde_json::to_vec(request).ok()?))
    } else {
        // A gallery draft may have the same name as an embedded theme.
        let file = theme::carried()
            .iter()
            .find(|file| file.name == entry.reference)?;
        Some(sha256(file.file.as_bytes()))
    }
}

fn matches_source(
    active: &theme::Theme,
    catalogue: &theme::repository::AvailableThemes,
    access: &DesktopThemeAccess,
) -> bool {
    if active.name != access.reference {
        return false;
    }
    let Some(entry) = catalogue.find(&access.reference) else {
        return false;
    };
    if entry.commit != access.commit
        || entry.preview_owner != access.preview_owner
        || identity(entry) != Some(access.identity)
    {
        return false;
    }
    // Compare resolved policy and parameters, not just name, as published themes can briefly keep
    // an old name.
    let mut expected = entry
        .theme
        .as_ref()
        .clone()
        .resolved(visual::current().preferences.accent);
    if !expected.daylight.is_empty() && active.daylight.is_empty() {
        expected.palette.clone_from(&active.palette);
        expected.daylight = Default::default();
    }
    &expected == active
}

fn matches_active_theme(access: &Arc<DesktopThemeAccess>) -> bool {
    let theme = theme::current();
    let catalogue = theme::repository::available();
    CHECKED.with(|held| {
        let mut held = held.borrow_mut();
        if let Some(checked) = held.as_ref() {
            if checked.theme.as_ptr() == Arc::as_ptr(&theme)
                && checked.catalogue.as_ptr() == Arc::as_ptr(&catalogue)
                && checked.access == *access
            {
                return checked.matches;
            }
        }
        let matches = matches_source(&theme, &catalogue, access);
        *held = Some(Checked {
            theme: Arc::downgrade(&theme),
            catalogue: Arc::downgrade(&catalogue),
            access: Arc::clone(access),
            matches,
        });
        matches
    })
}

/// Passive indicators never relax repository or pointer access. The
/// operation, identity and complete active recipe are still checked by allows.
pub(super) fn built_in_window_ground(state: &DesktopState) -> bool {
    state.theme_access.as_ref().is_some_and(|access| {
        access.commit.is_none()
            && access.preview_owner.is_none()
            && super::backgrounds::ground_operation() == Some(Operation::ReactToWindows)
    })
}

/// Check before consuming an input. The composition must also discard
/// candidate effects if a protected surface is discovered while drawing.
pub(super) fn allows(state: &DesktopState, operation: Operation) -> bool {
    let Some(access) = state.theme_access.as_ref() else {
        return false;
    };
    if !access.operations.contains(&operation)
        || !visual::screen_effects()
        || visual::high_contrast()
        || visual::reduced_motion()
        || state.appearance.lock_screen
        || state.appearance.scene_plane == ScenePlane::Exclusive
        || (shown_text::theme_effects_paused(state)
            && !(operation == Operation::ReactToWindows
                && shown_text::only_status_shown(state)
                && built_in_window_ground(state)))
    {
        return false;
    }
    let generation = generation_state(state);
    !generation.locked()
        && generation.shutdown.is_none()
        && generation.authentication.is_none()
        && matches_active_theme(access)
}

/// Shared eligibility for host-drawn title art and background geometry.
/// Neither path can treat a dialog or a desktop-owned target as an app.
pub(super) fn ordinary_window(window: &DesktopWindow) -> bool {
    let p = window.presentation;
    window.mapped
        && p.shown
        && !p.minimized
        && p.pointer_input == WindowPointerInput::Application
        && window.parent.is_none()
        && !window.client_modal
}

// Callers check the grant and the final composition's privacy first.
// Keep window objects here so background effects only receive geometry.
fn reaction_windows(state: &DesktopState) -> impl Iterator<Item = &DesktopWindow> {
    state
        .windows
        .iter()
        .filter(|window| ordinary_window(window))
}

/// Include the title bar to keep printed text clear of the whole window.
pub(super) fn window_extents(state: &DesktopState) -> impl Iterator<Item = Rect> + '_ {
    reaction_windows(state).map(window_extent)
}

/// A host-only continuity key and the one moving extent, after the caller
/// has checked both the final composition and permission to react.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct DragKey {
    window: u64,
    drag: Option<seeddesk_core::desktop_protocol::DesktopDragId>,
    pub index: usize,
    width: i32,
    height: i32,
}

impl DragKey {
    /// Ignore index so a lower window leaving the stack does not break carry continuity.
    pub(super) fn same_carry(self, other: Self) -> bool {
        Self {
            index: other.index,
            ..self
        } == other
    }
}

pub(super) fn moving_extent(state: &DesktopState) -> Option<(DragKey, Rect)> {
    let generation = generation_state(state);
    let drag = generation.drag.as_ref()?;
    let (index, window) = reaction_windows(state)
        .enumerate()
        .find(|(_, window)| window.id == drag.window)?;
    let rectangle = window_extent(window);
    Some((
        DragKey {
            window: window.id,
            drag: drag.drag_id,
            index,
            width: rectangle.width,
            height: rectangle.height,
        },
        rectangle,
    ))
}

/// A moving boundary is the client rectangle within the display. Skip
/// the effect if it cannot account for every boundary on this display.
pub(super) fn clipped_walls(state: &DesktopState, output: Rect, limit: usize) -> Option<Vec<Rect>> {
    let mut walls = Vec::new();
    for window in reaction_windows(state) {
        let r = window.rectangle;
        let x = output.x.max(r.x);
        let y = output.y.max(r.y);
        let width = output.right().min(r.right()) - x;
        let height = output.bottom().min(r.bottom()) - y;
        if width > 0 && height > 0 {
            if walls.len() == limit {
                return None;
            }
            walls.push(Rect {
                x,
                y,
                width,
                height,
            });
        }
    }
    Some(walls)
}

/// Remember the authority behind a composition that a held selection may
/// otherwise keep displaying after its source or permissions change.
pub(super) fn for_composition(state: &DesktopState, private: bool) -> Access {
    if private {
        return None;
    }
    state
        .theme_access
        .as_ref()
        .filter(|access| {
            access
                .operations
                .first()
                .is_some_and(|&operation| allows(state, operation))
        })
        .cloned()
}

/// Supply a broker observation in generation unit tests only. The same
/// identity and privacy checks apply to these observations.
#[cfg(test)]
pub(super) fn grant_for_test(state: &mut DesktopState, operations: &[Operation]) {
    state.theme_access = (!operations.is_empty()).then(|| {
        let catalogue = theme::repository::available();
        let entry = catalogue
            .find(&theme::current().name)
            .expect("active test theme");
        Arc::new(DesktopThemeAccess {
            reference: entry.reference.clone(),
            commit: entry.commit.clone(),
            preview_owner: entry.preview_owner.clone(),
            identity: identity(entry).expect("test theme declaration"),
            operations: operations.to_vec(),
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::tests::{desk_state, AppearanceGuard};

    #[test]
    fn desktop_access_follows_the_exact_active_theme_and_protection() {
        let _theme = AppearanceGuard::theme("paper", |_| {});
        let mut state = desk_state();
        let action = Operation::LinkControls;
        assert!(!allows(&state, action));
        grant_for_test(&mut state, &[action]);
        assert!(allows(&state, action));
        assert!(!allows(&state, Operation::ReadPointer));
        assert!(!allows(&state, Operation::ReactToWindows));
        assert!(!allows(&state, Operation::DeformWindows));

        let original = state.theme_access.clone();
        for mismatch in 0..3 {
            let access = Arc::make_mut(state.theme_access.as_mut().unwrap());
            match mismatch {
                0 => access.identity[0] ^= 1,
                1 => access.commit = Some("a".repeat(40)),
                _ => access.preview_owner = Some("b".repeat(32)),
            }
            assert!(!allows(&state, action));
            state.theme_access.clone_from(&original);
        }
        {
            let _other = AppearanceGuard::theme("kintsugi", |_| {});
            assert!(!allows(&state, action));
        }
        {
            let _changed = AppearanceGuard::theme("paper", |snapshot| {
                let mut published = theme::Published::of(&snapshot.preferences);
                published.theme.label = "Other".into();
                snapshot.theme = Some(Arc::new(published));
            });
            assert!(!allows(&state, action));
        }
        for setting in 0..3 {
            let _disabled = AppearanceGuard::theme("paper", |snapshot| match setting {
                0 => snapshot.preferences.high_contrast = true,
                1 => snapshot.preferences.reduced_motion = true,
                _ => snapshot.preferences.screen_effects = false,
            });
            assert!(!allows(&state, action));
        }
        // Built-in themes stay allowed over cards and private fields, pausing
        // only on exclusive planes (lock screen) and credential prompts.
        state.target_geometry.host_card_shown = true;
        assert!(allows(&state, action));
        state.target_geometry.host_card_shown = false;
        state.target_geometry.caret_sensitive = true;
        assert!(allows(&state, action));
        state.target_geometry.caret_sensitive = false;
        state.appearance.lock_screen = true;
        assert!(!allows(&state, action));
        state.appearance.lock_screen = false;
        state.appearance.scene_plane = ScenePlane::Exclusive;
        assert!(!allows(&state, action));
        state.appearance.scene_plane = ScenePlane::Chrome;
        assert!(allows(&state, action));
        assert!(for_composition(&state, true).is_none());
        grant_for_test(&mut state, &[]);
        assert!(!allows(&state, action));

        // External Asset Repository themes still pause over cards and private
        // fields as well as exclusive planes.
        {
            let _repo = AppearanceGuard::repository_theme("paper", |_| {});
            grant_for_test(&mut state, &[action]);
            assert!(allows(&state, action));
            state.target_geometry.host_card_shown = true;
            assert!(!allows(&state, action));
            state.target_geometry.host_card_shown = false;
            state.target_geometry.caret_sensitive = true;
            assert!(!allows(&state, action));
            state.target_geometry.caret_sensitive = false;
            state.appearance.lock_screen = true;
            assert!(!allows(&state, action));
            state.appearance.lock_screen = false;
            assert!(allows(&state, action));
        }
    }
}
