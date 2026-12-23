//! Unused panel-bar and title-bar space a theme's own module decorates, and
//! the bar's buttons switching that it is told of, for any theme whose
//! bundle asks for them — the desktop never asks which theme that is.
//!
//! Slots are gathered while the visible scene is composed and handed on only
//! for the composition that is shown, never for the capture, and only while
//! the theme's access allows them and nothing private shows. A bar button's
//! completed action is told as an impulse with a sequence number of its own,
//! so a repeated click is a change the broker sees; the broker renumbers
//! impulses on its own count (`ImpulseLedger`), so a restarted desktop
//! counting anew is heard and none is told twice.

use super::*;
use seeddesk_core::desktop_protocol::{
    DesktopChromeSlot, DesktopChromeSlotKind, DesktopControlImpulse, DesktopControlTransition,
    MAX_DESKTOP_CHROME_SLOTS, MAX_DESKTOP_CHROME_SLOT_CLIPS, MAX_DESKTOP_CONTROL_IMPULSES,
};
use seeddesk_ui::appearance::theme::{BundleChromeSlotKind, BundleWasmModule, Theme};

thread_local! {
    /// The slots the composition under way found.
    static GATHERED: RefCell<Vec<DesktopChromeSlot>> = const { RefCell::new(Vec::new()) };
    /// The newest impulse's sequence number.
    static LAST_IMPULSE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn module(theme: &Theme) -> Option<&BundleWasmModule> {
    theme.bundle.as_ref()?.wasm.as_ref()
}

/// Whether the theme's module decorates the panel bar, and may now.
pub(super) fn panel_bar_wanted(state: &DesktopState, theme: &Theme) -> bool {
    module(theme).is_some_and(|module| {
        module
            .chrome_slots
            .contains(&BundleChromeSlotKind::PanelBarSpare)
    }) && theme_access::allows(state, theme_access::Operation::LinkControls)
}

/// Whether the theme's module decorates title bars drawn at `detail`: the
/// room is measured only where a standard title bar draws its name as an
/// image, as for any other title art.
pub(super) fn title_bars_wanted(theme: &Theme, detail: SceneDetail) -> bool {
    module(theme).is_some_and(BundleWasmModule::decorates_title_bars)
        && detail == SceneDetail::IMAGES
        && seeddesk_ui::appearance::skin::Kind::TitleBar.draws_standard(theme)
}

/// The unused room on a title bar beside its name, the slot a module may
/// decorate. It uses the fitted layout so both displays agree even where the
/// name falls entirely on one of them, and checks ink overhangs and highlights
/// separately on the actual device grid. The room is the wider of those either
/// side of the name, `(x, advance)`, within `label`.
pub(super) fn title_bar_spare(
    bar: Rect,
    label: Rect,
    (text_x, advance): (i32, i32),
    marks: &[SolidSceneElement],
) -> Option<Rect> {
    let unit = i64::from(SCENE_UNITS_PER_PIXEL);
    let after = text_x + advance + 10;
    let before = text_x - 10;
    let rooms = [
        (!marks
            .iter()
            .any(|m| m.rectangle.right() > i64::from(after - 4) * unit))
        .then_some((after, label.right() - 4)),
        (!marks
            .iter()
            .any(|m| i64::from(m.rectangle.x) < i64::from(before + 4) * unit))
        .then_some((label.x + 4, before)),
    ];
    let (left, right) = rooms
        .into_iter()
        .flatten()
        .max_by_key(|(left, right)| right - left)?;
    let margin = 3.max(edge_width() + 1).max(focus_border_width() + 1);
    let height = (label.height - 2 * margin).min((right - left) / 4).min(36);
    // Multiples of four give the same device extent at every quarter
    // scale, regardless of the origin's fractional pixel alignment.
    let height = height / 4 * 4;
    (height >= 20).then(|| Rect {
        // Align to the frame, independent of fractional glyph rounding.
        x: (bar.x + (bar.width - height * 4) / 2).clamp(left, right - height * 4),
        y: label.y + (label.height - height) / 2,
        width: height * 4,
        height,
    })
}

/// Forgets what an earlier composition found.
pub(super) fn begin_composition() {
    GATHERED.with_borrow_mut(Vec::clear);
}

/// What this composition found.
pub(super) fn gathered() -> Vec<DesktopChromeSlot> {
    GATHERED.with_borrow_mut(std::mem::take)
}

fn offer(slot: DesktopChromeSlot) {
    GATHERED.with_borrow_mut(|slots| {
        if slots.len() < MAX_DESKTOP_CHROME_SLOTS {
            slots.push(slot);
        }
    });
}

/// Offers the panel bar's spare room on output `index`, while the theme's
/// module asks for it.
pub(super) fn offer_panel_bar(
    state: &DesktopState,
    output: ShellOutput,
    index: usize,
    view: &BarProjection,
) {
    if panel_bar_wanted(state, &shell_theme()) {
        if let Some(slot) = bar::spare_slot(state, output, index, view) {
            offer(slot);
        }
    }
}

/// Offers `window`'s title-bar room `strip` on output `output_index`, cut to
/// the pieces of its title bar no other window covers there. A window that
/// is not an ordinary one standing still with SeedDesk's own title bar, or
/// whose room shows in more pieces than a slot holds, is offered nothing.
pub(super) fn offer_title_bar(
    state: &DesktopState,
    window: &DesktopWindow,
    output_index: usize,
    strip: Rect,
    visible: &[Rect],
) {
    if !theme_access::allows(state, theme_access::Operation::ReactToWindows)
        || !theme_access::ordinary_window(window)
        || window.presentation.fullscreen
        || window.decoration != WindowDecoration::Server
        || state
            .remote_input
            .iter()
            .any(|remote| remote.window == window.id)
        || window_moving(state, window.id)
    {
        return;
    }
    let clips: Vec<Rect> = visible
        .iter()
        .filter_map(|&span| rectangle_intersection(strip, span))
        .filter(|clip| clip.width > 0 && clip.height > 0)
        .collect();
    if clips.is_empty() || clips.len() > MAX_DESKTOP_CHROME_SLOT_CLIPS {
        return;
    }
    let Ok(output_index) = u32::try_from(output_index) else {
        return;
    };
    offer(DesktopChromeSlot {
        kind: DesktopChromeSlotKind::WindowTitleSpare,
        output_index,
        target_window: Some(window.id),
        edge: 0,
        bounds: strip,
        anchor: Rect {
            x: window.rectangle.x,
            y: window.rectangle.y,
            width: 0,
            height: 0,
        },
        visible_clips: clips,
        linked_controls: Vec::new(),
        active_control_index: None,
    });
}

/// Hands the visible composition's slots to the broker, none from the
/// capture, and none at all while something private shows.
pub(super) fn settle(
    state: &mut DesktopState,
    private_input: bool,
    scene: &mut SceneComposition,
    capture: &mut SceneComposition,
) {
    capture.chrome_slots.clear();
    let slots = std::mem::take(&mut scene.chrome_slots);
    let slots = if private_input { Vec::new() } else { slots };
    // Written only when changed: writing the desktop's state tells it something changed.
    if state.appearance.gpu_scene.chrome_slots != slots {
        state.appearance.gpu_scene.chrome_slots = slots;
    }
}

/// Forgets the impulses an earlier event left: an answer carries only those
/// of the event it answers, and one the broker never adopts is lost with it.
pub(super) fn begin_event(state: &mut DesktopState) {
    // Touched only when there is something to forget, as any write to the desktop's state
    // counts as a change.
    if !state.appearance.gpu_scene.control_impulses.is_empty() {
        state.appearance.gpu_scene.control_impulses.clear();
    }
}

/// Tells the theme's module that the bar button of `window` on output
/// `output` completed `transition`, while its module links controls and its
/// access allows it.
pub(super) fn impulse(
    state: &mut DesktopState,
    output: usize,
    window: u64,
    transition: DesktopControlTransition,
) {
    let theme = shell_theme();
    if !module(&theme).is_some_and(BundleWasmModule::links_controls)
        || !theme_access::allows(state, theme_access::Operation::LinkControls)
    {
        return;
    }
    let Ok(output_index) = u32::try_from(output) else {
        return;
    };
    // Differs from the number the answer before carried, so a repeated click is a change; the
    // broker renumbers it on its own count.
    let seq = LAST_IMPULSE.with(|last| {
        let seq = last.get().saturating_add(1).max(motion_now());
        last.set(seq);
        seq
    });
    let impulses = &mut state.appearance.gpu_scene.control_impulses;
    if impulses.len() >= MAX_DESKTOP_CONTROL_IMPULSES {
        impulses.remove(0);
    }
    impulses.push(DesktopControlImpulse {
        seq,
        output_index,
        control_window_id: window,
        transition,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::tests::{desk_state, validated_event, AppearanceGuard};
    use seeddesk_core::desktop_protocol::validate_migration;
    use theme_access::Operation::{LinkControls, ReactToWindows};

    /// A shipped theme drawing standard title bars, given another's program whose module asks
    /// for `slots` and, where `links`, for the bar's controls, installed under its own name so
    /// access can be granted to it. Neither theme's name matters.
    fn asking(slots: &[BundleChromeSlotKind], links: bool) -> AppearanceGuard {
        shown_text::reset();
        retained_scene::reset_session();
        let program = seeddesk_ui::appearance::theme::named("paper").expect("a shipped theme");
        let mut theme = seeddesk_ui::appearance::theme::named("zoetrope").expect("a shipped theme");
        theme.bundle = program.bundle;
        let module = theme
            .bundle
            .as_mut()
            .and_then(|bundle| bundle.wasm.as_mut())
            .expect("a theme with a program");
        module.chrome_slots = slots.to_vec();
        module.links_controls = links;
        AppearanceGuard::installed(theme, |_| {}).with_cleanup(|| {
            shown_text::reset();
            retained_scene::reset_session();
            invalidate_scene_refresh_cache();
        })
    }

    fn framed() -> DesktopState {
        let mut state = desk_state();
        state.windows.truncate(2);
        for (index, window) in state.windows.iter_mut().enumerate() {
            window.decoration = WindowDecoration::Server;
            window.title = if index == 0 { "Calculator" } else { "Notepad" }.into();
            window.rectangle = Rect {
                x: 192,
                y: 170 + 390 * index as i32,
                width: 500,
                height: 310,
            };
        }
        state.focused_window = Some(2);
        migrate_state(state)
    }

    fn refresh(state: &mut DesktopState) {
        let before = state.clone();
        refresh_scene(state);
        validate_migration(&before, state).unwrap();
    }

    fn kinds(state: &DesktopState) -> Vec<DesktopChromeSlotKind> {
        let mut kinds: Vec<_> = state
            .appearance
            .gpu_scene
            .chrome_slots
            .iter()
            .map(|slot| slot.kind)
            .collect();
        kinds.dedup();
        kinds
    }

    #[test]
    fn a_module_is_handed_the_bar_s_and_title_bars_spare_room_only_as_it_asks_and_is_granted() {
        use BundleChromeSlotKind::{PanelBarSpare, WindowTitleSpare};
        let _guard = asking(&[PanelBarSpare, WindowTitleSpare], false);
        let mut state = framed();
        refresh(&mut state);
        assert!(kinds(&state).is_empty(), "nothing without access");
        theme_access::grant_for_test(&mut state, &[LinkControls]);
        refresh(&mut state);
        assert_eq!(kinds(&state), [DesktopChromeSlotKind::PanelBarSpare]);
        theme_access::grant_for_test(&mut state, &[ReactToWindows]);
        refresh(&mut state);
        assert_eq!(kinds(&state), [DesktopChromeSlotKind::WindowTitleSpare]);
        theme_access::grant_for_test(&mut state, &[LinkControls, ReactToWindows]);
        refresh(&mut state);
        assert_eq!(
            kinds(&state),
            [
                DesktopChromeSlotKind::WindowTitleSpare,
                DesktopChromeSlotKind::PanelBarSpare
            ]
        );

        // The bar's strip lies past its buttons, its rail along the inner margin clear of every
        // button, and it links each available single-window button.
        let slots = state.appearance.gpu_scene.chrome_slots.clone();
        let bar = slots
            .iter()
            .find(|slot| slot.kind == DesktopChromeSlotKind::PanelBarSpare)
            .unwrap();
        let output = shell_outputs(&state)[0];
        let buttons = displayed_window_buttons(&state, 0);
        let within = |inner: Rect, outer: Rect| rectangle_intersection(inner, outer) == Some(inner);
        assert!(within(bar.bounds, bar_rect(output)), "{bar:?}");
        assert!(within(bar.anchor, bar_rect(output)), "{bar:?}");
        for button in &buttons {
            for clip in &bar.visible_clips {
                assert!(
                    rectangle_intersection(*clip, button.rectangle).is_none(),
                    "{clip:?} covers a button at {:?}",
                    button.rectangle
                );
            }
        }
        let linked: Vec<u64> = buttons
            .iter()
            .filter(|b| b.available && b.entry.windows.len() == 1)
            .map(|b| b.entry.windows[0])
            .collect();
        assert_eq!(bar.linked_controls, linked);
        assert_eq!(
            bar.active_control_index
                .map(|at| bar.linked_controls[at as usize]),
            Some(2)
        );
        // Each title bar's room lies in its own title bar, beside its name.
        for slot in slots
            .iter()
            .filter(|slot| slot.kind == DesktopChromeSlotKind::WindowTitleSpare)
        {
            let window = state
                .windows
                .iter()
                .find(|window| Some(window.id) == slot.target_window)
                .unwrap();
            let title = window_title_bar(window).unwrap();
            assert!(within(slot.bounds, title), "{slot:?}");
            assert_eq!(
                (slot.anchor.x, slot.anchor.y),
                (window.rectangle.x, window.rectangle.y)
            );
            assert!(slot
                .visible_clips
                .iter()
                .all(|clip| within(*clip, slot.bounds)));
        }

        // Never under stillness, contrast or effects off.
        let ordinary = seeddesk_ui::appearance::current();
        for mode in 0..3 {
            let mut settings = ordinary.clone();
            match mode {
                0 => settings.preferences.reduced_motion = true,
                1 => settings.preferences.high_contrast = true,
                _ => settings.preferences.screen_effects = false,
            }
            seeddesk_ui::appearance::adopt(settings);
            refresh(&mut state);
            assert!(kinds(&state).is_empty(), "mode {mode}");
            seeddesk_ui::appearance::adopt(ordinary.clone());
        }
        refresh(&mut state);
        assert_eq!(kinds(&state).len(), 2);
        // Nor while a host card shows over a repository theme.
        state.target_geometry.host_card_shown = true;
        refresh(&mut state);
        assert!(kinds(&state).is_empty());
    }

    #[test]
    fn a_module_that_asks_for_no_slot_is_handed_none_and_costs_the_desktop_nothing() {
        let _guard = asking(&[], false);
        let mut state = framed();
        theme_access::grant_for_test(&mut state, &[LinkControls, ReactToWindows]);
        refresh(&mut state);
        assert!(state.appearance.gpu_scene.chrome_slots.is_empty());
    }

    #[test]
    fn a_bar_button_s_completed_action_is_one_rising_impulse_while_its_module_links_controls() {
        use seeddesk_core::desktop_protocol::DesktopControlTransition::{Hide, Show, Switch};
        let press = |mut state: DesktopState, window: u64| {
            let r = displayed_window_buttons(&state, 0)
                .into_iter()
                .find(|b| b.entry.window() == Some(window))
                .expect("mapped window button")
                .rectangle;
            let at = Point {
                x: f64::from(r.x + r.width / 2),
                y: f64::from(r.y + r.height / 2),
            };
            state = validated_event(
                state,
                crate::desktop::tests::pointer_down_event(PRIMARY_POINTER_BUTTON, at),
            );
            validated_event(
                state,
                crate::desktop::tests::pointer_up_event(PRIMARY_POINTER_BUTTON, at),
            )
        };
        let impulses = |state: &DesktopState| {
            state
                .appearance
                .gpu_scene
                .control_impulses
                .iter()
                .map(|impulse| (impulse.control_window_id, impulse.transition, impulse.seq))
                .collect::<Vec<_>>()
        };
        {
            let _guard = asking(&[], true);
            let mut state = framed();
            // Without access, no impulse.
            state = press(state, 1);
            assert!(impulses(&state).is_empty());
            theme_access::grant_for_test(&mut state, &[LinkControls]);
            state = press(state, 2);
            let switched = impulses(&state);
            assert!(
                matches!(switched[..], [(2, Switch, _)]),
                "the press answered carries its own impulse: {switched:?}"
            );
            // Pressing the focused window's button puts it away; pressing again brings it back.
            state = press(state, 2);
            let hidden = impulses(&state);
            assert!(matches!(hidden[..], [(2, Hide, _)]), "{hidden:?}");
            state = press(state, 2);
            let shown = impulses(&state);
            assert!(matches!(shown[..], [(2, Show, _)]), "{shown:?}");
            assert!(switched[0].2 < hidden[0].2 && hidden[0].2 < shown[0].2);
            // An answer to another event carries none of them.
            state = validated_event(state, crate::desktop::tests::pointer_motion(5.0, 5.0));
            assert!(impulses(&state).is_empty());
        }
        // A module that does not link controls is told nothing.
        let _guard = asking(&[], false);
        let mut state = framed();
        theme_access::grant_for_test(&mut state, &[LinkControls]);
        state = press(state, 1);
        assert!(impulses(&state).is_empty());
    }
}
