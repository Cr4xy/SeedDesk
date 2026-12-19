//! Motion belongs to the generation and to one displayed strip. Only a
//! completed action on a real window button supplies a driving impulse.
//! No control, target or client information enters the theme or its sound.

use super::*;
use seeddesk_ui::appearance::{
    motion::frame_micros,
    theme::reactions::mechanism::{Mechanism, Strike, Train},
};

mod instrument;

struct Link {
    output: usize,
    // Keep only enough local identity to break the link on removal or
    // reorder. The mechanics see only the ordinal of the driving shaft.
    order: Vec<u64>,
    theme: String,
    model: Mechanism,
    train: Train,
    last: u64,
    impact: Option<Strike>,
    art: Option<instrument::Art>,
}

thread_local! {
    static LINK: RefCell<Option<Link>> = const { RefCell::new(None) };
}

fn permitted(state: &DesktopState) -> bool {
    theme_access::allows(state, theme_access::Operation::LinkControls)
        && !theme_audio_policy::paused(state)
}

impl Link {
    fn permitted(&self, state: &DesktopState) -> bool {
        let theme = shell_theme();
        theme.name == self.theme
            && theme.reactions.mechanism.as_ref() == Some(&self.model)
            && permitted(state)
    }

    fn advance(&mut self) {
        let now = motion_now();
        if now != self.last && self.train.moving() {
            self.impact = self
                .train
                .advance(&self.model, now.saturating_sub(self.last))
                .or(self.impact);
            self.art = None;
        }
        self.last = now;
    }
}

fn linked(view: &BarProjection, count: usize) -> impl Iterator<Item = (u64, Rect)> + '_ {
    view.buttons
        .iter()
        .filter_map(|b| {
            if b.available && b.entry.windows.len() == 1 {
                Some((b.entry.windows[0], b.rectangle))
            } else {
                None
            }
        })
        .take(count)
}

/// A switch winds in the direction of travel. Putting away unwinds,
/// bringing back winds. An unavailable or grouped chip has no shaft.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::desktop) enum Drive {
    Hide,
    Show,
    Switch,
}

pub(in crate::desktop) fn drive_link(
    state: &DesktopState,
    output: usize,
    window: u64,
    action: Drive,
) {
    let theme = shell_theme();
    let Some(model) = &theme.reactions.mechanism else {
        forget();
        return;
    };
    if !permitted(state) {
        forget();
        return;
    }
    let Some(view) = displayed_bar_projection(state, output) else {
        return;
    };
    let order: Vec<_> = linked(&view, model.teeth.len()).map(|(id, _)| id).collect();
    let Some(at) = order.iter().position(|&id| id == window) else {
        return;
    };
    if order.is_empty() || view.scrollbar.is_some() {
        return;
    }
    LINK.with_borrow_mut(|held| {
        if held
            .as_ref()
            .is_some_and(|old| old.output != output || old.order != order || !old.permitted(state))
        {
            *held = None;
        }
        let link = held.get_or_insert_with(|| Link {
            output,
            order,
            theme: theme.name.clone(),
            model: model.clone(),
            train: Train::default(),
            last: motion_now(),
            impact: None,
            art: None,
        });
        link.advance();
        link.train.push(
            model,
            at,
            action == Drive::Hide || (action == Drive::Switch && at < link.train.active()),
        );
        link.art = None;
    });
}

fn forget() {
    LINK.with_borrow_mut(|link| *link = None);
}

/// Multiple composition candidates may use the same art at one instant.
/// Insert it at bar depth, so menus and higher surfaces cover it as usual.
pub(in crate::desktop) fn place_link(
    state: &DesktopState,
    output: ShellOutput,
    index: usize,
    view: &BarProjection,
    scene: &mut SceneLayers<'_>,
) {
    LINK.with_borrow_mut(|held| {
        if held.as_ref().is_some_and(|link| link.output != index) {
            return;
        }
        let theme = shell_theme();
        let Some(model) = theme.reactions.mechanism.as_ref() else {
            *held = None;
            return;
        };
        if view.scrollbar.is_some() || !permitted(state) {
            *held = None;
            return;
        }
        let shafts = || linked(view, model.teeth.len()).map(|(id, _)| id);
        if held.as_ref().is_none_or(|link| {
            link.theme != theme.name
                || link.model != *model
                || !shafts().eq(link.order.iter().copied())
        }) {
            let order: Vec<_> = shafts().collect();
            if order.is_empty() {
                *held = None;
                return;
            }
            let focused = focused_window_place(state);
            let at = order
                .iter()
                .position(|&id| Some(id) == focused)
                .unwrap_or(0);
            *held = Some(Link {
                output: index,
                order,
                theme: theme.name.clone(),
                model: model.clone(),
                train: Train::engage(model, at),
                last: motion_now(),
                impact: None,
                art: None,
            });
        }
        let Some(link) = held.as_mut() else { return };
        let Some(place) = instrument::place(OutputGrid::of(state, index), output, view, link)
        else {
            *held = None;
            return;
        };
        link.advance();
        if link.art.as_ref().is_none_or(|art| art.place != place) {
            link.art = Some(instrument::draw(place, link));
        }
        if let Some(art) = &link.art {
            art.push(scene);
        }
    });
}

/// Only the selected, visible composition can play or request a frame.
/// A private surface can appear during composition. Remove the whole
/// instrument from that very frame, and always from the capture projection.
pub(in crate::desktop) fn settle_mechanism(
    state: &DesktopState,
    private_input: bool,
    scene: &mut SceneComposition,
    capture: &mut SceneComposition,
) {
    LINK.with_borrow_mut(|held| {
        let Some(link) = held.as_mut() else { return };
        let Some(art) = &link.art else {
            *held = None;
            return;
        };
        capture.rasters.retain(|raster| !art.owns(raster));
        if private_input || !link.permitted(state) || !scene.rasters.iter().any(|r| art.owns(r)) {
            scene.rasters.retain(|raster| !art.owns(raster));
            *held = None;
            return;
        }
        if let Some(impact) = link.impact.take() {
            if !shown_text::holding() {
                sound_mechanism(state, &link.model, impact);
            }
        }
        if link.train.moving() {
            redraw_motion_in(frame_micros());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::tests::{
        desk_state, pointer_down_event, pointer_up_event, validated_event, validated_wake,
        AppearanceGuard,
    };
    use seeddesk_ui::appearance;

    fn press(mut state: DesktopState, window: u64) -> DesktopState {
        let _clock = HeldBarButtonClock::at_now();
        let r = displayed_window_buttons(&state, 0)
            .into_iter()
            .find(|b| b.entry.window() == Some(window))
            .expect("mapped window button")
            .rectangle;
        let at = Point {
            x: f64::from(r.x + r.width / 2),
            y: f64::from(r.y + r.height / 2),
        };
        state = validated_event(state, pointer_down_event(PRIMARY_POINTER_BUTTON, at));
        validated_event(state, pointer_up_event(PRIMARY_POINTER_BUTTON, at))
    }

    fn grant(state: &mut DesktopState) {
        theme_access::grant_for_test(state, &[theme_access::Operation::LinkControls]);
    }

    fn engaged() -> bool {
        LINK.with_borrow(Option::is_some)
    }

    fn strikes() -> usize {
        crate::sound::recordings()
            .iter()
            .filter(|sound| sound.name.starts_with("mesh_") || sound.name.starts_with("pawl_"))
            .count()
    }

    #[test]
    fn bar_link_requires_access_and_stops_on_private_frames() {
        let _appearance = AppearanceGuard::theme("escapement", |_| {});
        let mut state = press(desk_state(), 2);
        assert_eq!(state.focused_window, Some(2));
        assert!(!engaged());
        let before = strikes();
        let buttons = displayed_window_buttons(&state, 0);
        grant(&mut state);
        refresh_scene(&mut state);
        assert_eq!(buttons, displayed_window_buttons(&state, 0));
        let pose = || {
            LINK.with_borrow(|held| {
                let link = held.as_ref().expect("eligible controls mount immediately");
                assert!(link.art.is_some());
                (
                    link.train.moving(),
                    link.train.pinion(0),
                    link.train.flywheel(2),
                )
            })
        };
        let mounted = pose();
        assert!(mounted.0);
        for _ in 0..8 {
            state = validated_wake(state, 20_000);
        }
        let winding = pose();
        assert_ne!(winding.1, mounted.1);
        assert_ne!(winding.2, mounted.2);
        state = validated_wake(state, 2_000_000);
        let seated = pose();
        assert!(!seated.0);
        refresh_scene(&mut state);
        assert_eq!(motion_wake(), None);
        assert_eq!(pose(), seated);
        assert_eq!(strikes(), before);
        theme_access::grant_for_test(&mut state, &[]);
        refresh_scene(&mut state);
        assert!(!engaged());
        grant(&mut state);
        refresh_scene(&mut state);
        assert_eq!(pose(), mounted);
        // Built-in Escapement stays engaged across sensitive fields and host
        // cards, pausing only on exclusive surfaces, lock and disabled settings.
        state = press(state, 1);
        assert!(engaged());
        state.target_geometry.caret_sensitive = true;
        state = validated_wake(state, 35_000);
        assert!(engaged());
        state.target_geometry.caret_sensitive = false;
        state = validated_wake(state, 50_000);
        state = press(state, 2);
        assert!(engaged());
        theme_access::grant_for_test(&mut state, &[]);
        state = validated_wake(state, 35_000);
        assert!(!engaged());
        assert_eq!(strikes(), before);

        grant(&mut state);
        let ordinary = appearance::current();
        for mode in 0..4 {
            let mut settings = ordinary.clone();
            match mode {
                0 => settings.preferences.reduced_motion = true,
                1 => settings.preferences.high_contrast = true,
                2 => settings.preferences.screen_effects = false,
                _ => settings = appearance::Snapshot::default(),
            }
            drive_link(&state, 0, 1, Drive::Switch);
            assert!(engaged());
            appearance::adopt(settings);
            refresh_scene(&mut state);
            assert!(!engaged());
            appearance::adopt(ordinary.clone());
        }
        drive_link(&state, 0, 1, Drive::Switch);
        assert!(engaged());
        state.target_geometry.host_card_shown = true;
        refresh_scene(&mut state);
        assert!(engaged());
        state.target_geometry.host_card_shown = false;
        refresh_scene(&mut state);
        drive_link(&state, 0, 1, Drive::Switch);
        assert!(engaged());
        state.power.lock_required = true;
        refresh_scene(&mut state);
        assert!(!engaged());
        state.power.lock_required = false;

        // External Asset Repository themes still disengage on sensitive fields
        // and open host cards.
        {
            let _repo = AppearanceGuard::repository_theme("escapement", |_| {});
            grant(&mut state);
            refresh_scene(&mut state);
            drive_link(&state, 0, 1, Drive::Switch);
            assert!(engaged());
            state.target_geometry.caret_sensitive = true;
            refresh_scene(&mut state);
            assert!(!engaged());
            state.target_geometry.caret_sensitive = false;
            refresh_scene(&mut state);
            drive_link(&state, 0, 1, Drive::Switch);
            assert!(engaged());
            state.target_geometry.host_card_shown = true;
            refresh_scene(&mut state);
            assert!(!engaged());
            state.target_geometry.host_card_shown = false;
        }
    }

    #[test]
    fn bar_link_leaves_buttons_unchanged_and_releases_its_clock() {
        let _appearance = AppearanceGuard::theme("escapement", |_| {});
        let mut state = desk_state();
        grant(&mut state);
        // Hold back presentation at a real, as yet unheard contact.
        // Start each run from rest using the ordinary bar action.
        for (window, private) in [(2, false), (1, true)] {
            let before = strikes();
            state = press(state, window);
            assert_eq!(state.focused_window, Some(window));
            let buttons = displayed_window_buttons(&state, 0);
            assert!(engaged());
            let _ = advance_motion(&mut state, 35_000);
            let mut candidate = compose_scene(&state, None, SceneDetail::IMAGES);
            let mut capture = candidate.clone();
            let ids = LINK.with_borrow(|held| {
                let link = held.as_ref().unwrap();
                assert!(link.impact.is_some(), "the train has a pending impact");
                let art = link.art.as_ref().unwrap();
                let mut ids = Vec::new();
                for image in candidate.rasters.iter().filter(|r| art.owns(r)) {
                    assert!(!image.pointer_opaque);
                    assert!(buttons
                        .iter()
                        .all(|b| !image.rectangle.intersects(b.hitbox())));
                    ids.push(image.image.id.clone());
                }
                ids
            });
            assert_eq!(ids.len(), 2);
            assert_ne!(ids[0], ids[1]);
            let count = |scene: &SceneComposition| {
                scene
                    .rasters
                    .iter()
                    .filter(|r| ids.contains(&r.image.id))
                    .count()
            };
            assert_eq!(count(&capture), 2);
            assert_eq!(strikes(), before);
            let other = candidate.rasters.len() - 2;
            settle_mechanism(&state, private, &mut candidate, &mut capture);
            assert_eq!(engaged(), !private);
            assert_eq!(count(&capture), 0);
            assert_eq!(capture.rasters.len(), other);
            assert_eq!(count(&candidate), if private { 0 } else { 2 });
            assert_eq!(candidate.rasters.len(), other + count(&candidate));
            assert_eq!(strikes(), before + usize::from(!private));
            assert_eq!(buttons, displayed_window_buttons(&state, 0));
            if !private {
                state = validated_wake(state, 2_000_000);
                assert_eq!(strikes(), before + 1);
            }
        }
        let initial = strikes();
        let mut quiet = appearance::current();
        quiet.preferences.event_sounds = false;
        appearance::adopt(quiet);
        state = press(state, 1);
        assert_ne!(state.focused_window, Some(1));
        state = validated_wake(state, 125_000);
        state = press(state, 1);
        assert_eq!(state.focused_window, Some(1));
        state = validated_wake(state, 35_000);
        assert!(engaged());
        assert_eq!(initial, strikes());
        state = validated_wake(state, 2_000_000);
        assert!(!LINK.with_borrow(|held| held.as_ref().unwrap().train.moving()));
        refresh_scene(&mut state);
        assert_eq!(motion_wake(), None);
        assert_eq!(initial, strikes());
        forget();

        // Native raster edges at fractional scale, including side bars.
        for (edge, scale) in BarEdge::ALL.into_iter().zip([125, 175, 200, 150]) {
            let mut state = desk_state();
            let name = state.displays[0].name.clone();
            update_persistent_state(&mut state, |persistent| {
                persistent.bar_edges.insert(name, edge);
            });
            let screen = &mut state.displays[0];
            screen.scale_percent = scale;
            screen.mode.width = 1920 * scale as i32 / 100;
            screen.mode.height = 1080 * scale as i32 / 100;
            screen.modes = vec![screen.mode];
            grant(&mut state);
            let mut state = press(state, 2);
            state = validated_wake(state, 35_000);
            let output = shell_outputs(&state)[0];
            assert_eq!(output.edge, edge);
            let view = displayed_bar_projection(&state, 0).unwrap();
            let mut narrow = view.clone();
            narrow.strip = edge.span(
                view.strip,
                edge.start(view.strip),
                edge.length(view.buttons[0].rectangle),
            );
            let scene = compose_scene(&state, None, SceneDetail::IMAGES);
            LINK.with_borrow(|held| {
                let link = held.as_ref().expect("linked on every edge");
                assert!(
                    instrument::place(OutputGrid::of(&state, 0), output, &narrow, link).is_none()
                );
                let art = link.art.as_ref().unwrap();
                let bytes: usize = scene
                    .rasters
                    .iter()
                    .filter(|r| art.owns(r))
                    .map(|r| r.image.pixels.len())
                    .sum();
                assert!(bytes > 0 && bytes < 512 * 1024);
                println!("{edge:?} {scale}%: {bytes} bytes of raster art");
            });
            assert_eq!(initial, strikes());
            forget();
        }
    }

    #[test]
    fn bar_link_tracks_visible_single_windows_without_restarting_unchanged_gearing() {
        use crate::desktop::tests::{rect, test_window};
        let _appearance = AppearanceGuard::theme("escapement", |_| {});
        let mut state = desk_state();
        grant(&mut state);
        refresh_scene(&mut state);
        let before = strikes();
        let order = || {
            LINK.with_borrow(|held| {
                held.as_ref()
                    .map(|link| link.order.clone())
                    .unwrap_or_default()
            })
        };
        let pose = || LINK.with_borrow(|held| held.as_ref().unwrap().train.clone());
        assert_eq!(order(), [1, 2]);
        let window = |id| test_window(id, rect(0, 0, 400, 300));
        for id in [4, 5] {
            state.windows.push(window(id));
            state = migrate_state(state);
            assert_eq!(
                order(),
                if id == 4 {
                    vec![1, 2, 4]
                } else {
                    vec![1, 2, 4, 5]
                }
            );
            assert!(pose().moving());
        }
        state = validated_wake(state, 2_000_000);
        let resting = pose();
        assert!(!resting.moving());
        state.windows.iter_mut().find(|w| w.id == 5).unwrap().title = "Renamed".into();
        state = migrate_state(state);
        assert_eq!(pose(), resting, "an unchanged order keeps its seated pose");
        let buttons = displayed_window_buttons(&state, 0);
        refresh_scene(&mut state);
        assert_eq!(displayed_window_buttons(&state, 0), buttons);
        assert_eq!(motion_wake(), None);

        // A real minimize and return keep all four places. Hold back the
        // next collision until an interior place disappears before delivery.
        let target = focused_window_place(&state).expect("the foreground window");
        state = press(state, target);
        assert_ne!(focused_window_place(&state), Some(target));
        assert_eq!(order(), [1, 2, 4, 5]);
        state = validated_wake(state, 2_000_000);
        assert!(!window_is_shown(&state, target));
        state = press(state, target);
        assert!(window_is_shown(&state, target));
        assert_eq!(focused_window_place(&state), Some(target));
        assert_eq!(order(), [1, 2, 4, 5]);
        let _ = advance_motion(&mut state, 45_000);
        let _ = compose_scene(&state, None, SceneDetail::IMAGES);
        assert!(LINK.with_borrow(|held| held.as_ref().unwrap().impact.is_some()));
        state.pointer = Point { x: 40.0, y: 40.0 };
        state.windows.retain(|w| w.id != 2);
        state = migrate_state(state);
        assert_eq!(order(), [1, 4, 5]);
        assert!(LINK.with_borrow(|held| held.as_ref().unwrap().impact.is_none()));
        assert_eq!(strikes(), before, "never play an impact for a former train");
        for id in [5, 4] {
            state.windows.retain(|w| w.id != id);
            state = migrate_state(state);
            assert_eq!(order(), if id == 5 { vec![1, 4] } else { vec![1] });
        }
        // One available shaft can still turn the flywheel. Minimise
        // and restore without borrowing a second button or a new target.
        assert!(engaged());
        state = press(state, 1);
        assert!(pose().moving());
        assert_eq!(order(), [1]);
        state = press(state, 1);
        assert_eq!(order(), [1]);
        // Leave the chip before changing the order. A hovered chip
        // deliberately pins the visible bar projection.
        state.pointer = Point { x: 40.0, y: 40.0 };
        let mut fourth = window(4);
        fourth.client_app_id = "editor".into();
        state.windows.push(fourth);
        state = migrate_state(state);
        assert_eq!(order(), [1, 4]);
        assert!(pose().moving());
        let mut sibling = window(5);
        sibling.client_app_id = "editor".into();
        state.windows.push(sibling);
        state = migrate_state(state);
        assert!(displayed_window_buttons(&state, 0)
            .iter()
            .any(|b| b.entry.windows.len() == 2));
        assert_eq!(order(), [1], "a grouped chip offers no individual shaft");

        state.windows.extend((6..=12).map(window));
        state = migrate_state(state);
        assert_eq!(order(), [1, 6, 7, 8, 9, 10]);
        let capped = pose();
        drive_link(&state, 0, 12, Drive::Switch);
        assert_eq!(pose(), capped);
        state.windows.extend((13..=90).map(window));
        state = migrate_state(state);
        assert!(displayed_bar_projection(&state, 0)
            .unwrap()
            .scrollbar
            .is_some());
        assert!(!engaged());
        assert_eq!(strikes(), before);
    }
}
