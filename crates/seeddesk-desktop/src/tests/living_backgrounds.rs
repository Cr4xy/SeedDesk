//! The theme's living background as the desktop hands it to the broker.
use super::*;
use seeddesk_ui::appearance::living_background::{self, BATTERY_SLOWDOWN};
use seeddesk_ui::appearance::theme::{named, Theme};
use seeddesk_ui::appearance::{Background, Snapshot};

fn adopting(theme: Theme, choose: impl FnOnce(&mut Snapshot)) -> AppearanceGuard {
    let guard = AppearanceGuard::adopting(theme, choose).with_cleanup(|| hold_desktop_rain(None));
    hold_desktop_rain(Some(false));
    guard
}

fn composed() -> DesktopState {
    let mut state = ticked_desk_state();
    refresh_scene(&mut state);
    state
}

fn shipped(name: &str) -> Theme {
    named(name).expect("it ships")
}

#[test]
fn original_draws_no_living_background_and_the_other_themes_draw_their_own() {
    {
        let _restore = adopting(Theme::original(), |_| {});
        assert_eq!(composed().appearance.gpu_scene.background_program, None);
    }
    for (name, background) in [
        ("sci-fi", "starfield"),
        ("paper", "desk_light"),
        ("conversation-pit", "lava"),
        ("kintsugi", "kintsugi"),
        ("vitrail", "vitrail"),
    ] {
        let theme = shipped(name);
        assert_eq!(
            theme
                .living_background
                .as_ref()
                .map(|spec| spec.name.as_str()),
            Some(background)
        );
        let _restore = adopting(theme, |_| {});
        let state = composed();
        let sent = state
            .appearance
            .gpu_scene
            .background_program
            .clone()
            .unwrap_or_else(|| panic!("{name} draws its background"));
        assert!(sent.source.contains("vec3 seeddesk_background(vec2 uv)"));
        state
            .appearance
            .gpu_scene
            .validate(&state.windows, &state.outputs)
            .expect("the broker adopts the background");
    }
}

#[test]
fn screen_effects_off_high_contrast_a_chosen_background_or_the_lock_draw_the_plain_desktop() {
    let theme = shipped("sci-fi");
    {
        let _restore = adopting(theme.clone(), |snapshot| {
            snapshot.preferences.screen_effects = false;
        });
        assert_eq!(composed().appearance.gpu_scene.background_program, None);
    }
    {
        let _restore = adopting(theme.clone(), |snapshot| {
            snapshot.preferences.high_contrast = true;
        });
        assert_eq!(composed().appearance.gpu_scene.background_program, None);
    }
    {
        let _restore = adopting(theme.clone(), |snapshot| {
            snapshot.preferences.background = Background::Solid { rgb: [9, 9, 9] };
            snapshot.preferences.outputs.clear();
        });
        assert_eq!(composed().appearance.gpu_scene.background_program, None);
    }
    let _restore = adopting(theme, |_| {});
    let mut state = ticked_desk_state();
    update_generation_state(&mut state, |generation| {
        generation.lock = Some(Lock::default())
    });
    refresh_scene(&mut state);
    assert_eq!(state.appearance.gpu_scene.background_program, None);
}

#[test]
fn reduce_motion_holds_the_background_still_and_battery_slows_its_steps() {
    let theme = shipped("sci-fi");
    let moving = {
        let _restore = adopting(theme.clone(), |_| {});
        composed()
            .appearance
            .gpu_scene
            .background_program
            .clone()
            .unwrap()
    };
    assert!(moving.moves());
    {
        let _restore = adopting(theme.clone(), |snapshot| {
            snapshot.preferences.reduced_motion = true;
        });
        let still = composed()
            .appearance
            .gpu_scene
            .background_program
            .clone()
            .unwrap();
        assert!(!still.moves());
        assert!(!still.source.contains("time_seconds"));
    }
    let _restore = adopting(theme, |_| {});
    let mut state = ticked_desk_state();
    state.power.on_battery = Some(true);
    refresh_scene(&mut state);
    let slow = state
        .appearance
        .gpu_scene
        .background_program
        .clone()
        .unwrap();
    assert_eq!(slow.step_millis, moving.step_millis * BATTERY_SLOWDOWN);
    assert_eq!(slow.source, moving.source);
}

#[test]
fn paper_s_desk_moves_only_while_the_forecast_says_it_rains() {
    let _restore = adopting(shipped("paper"), |_| {});
    let dry = composed()
        .appearance
        .gpu_scene
        .background_program
        .clone()
        .unwrap();
    assert!(!dry.moves(), "a dry desk is drawn once");
    hold_desktop_rain(Some(true));
    let wet = composed()
        .appearance
        .gpu_scene
        .background_program
        .clone()
        .unwrap();
    assert!(wet.moves(), "rain runs down the window");
    assert_ne!(dry.parameters, wet.parameters);
}

#[test]
fn the_background_is_handed_the_theme_s_desktop_colour_and_the_hour() {
    let theme = shipped("conversation-pit");
    let base = theme.palette.shell.desktop_background;
    let _restore = adopting(theme.clone(), |_| {});
    let state = composed();
    let sent = state
        .appearance
        .gpu_scene
        .background_program
        .clone()
        .unwrap();
    let spec = theme.living_background.clone().unwrap();
    let clock = owned_generation_state(&state).clock;
    let minutes = clock.map_or(720, |time| {
        u16::from(time.hour) * 60 + u16::from(time.minute)
    });
    let program = living_background::program(
        &spec,
        &living_background::Surroundings {
            base,
            day: f32::from(minutes / 5) / 288.0,
            rain: false,
            still: false,
            on_battery: false,
        },
    )
    .unwrap();
    assert_eq!(sent.parameters, program.parameters);
    assert_eq!(sent.source, program.source);
}
