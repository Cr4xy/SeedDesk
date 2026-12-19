//! The theme's screen effect as the desktop hands it to the broker.
use super::*;
use seeddesk_ui::appearance::effect::{self, example, gallery_theme, Layer, Value};
use seeddesk_ui::appearance::theme::Theme;
use seeddesk_ui::appearance::Snapshot;

fn adopting(theme: Theme, choose: impl FnOnce(&mut Snapshot)) -> AppearanceGuard {
    AppearanceGuard::adopting(theme, choose)
}

fn composed() -> DesktopState {
    let mut state = ticked_desk_state();
    refresh_scene(&mut state);
    state
}

fn layer(name: &str, values: &[(&str, f64)]) -> Layer {
    let mut layer = example(name).expect("the library has the effect");
    for (parameter, value) in values {
        layer
            .parameters
            .insert((*parameter).to_owned(), Value::Number(*value));
    }
    layer
}

fn moving() -> Theme {
    let mut theme = Theme::original();
    theme.name = "moving-lines".into();
    theme.effect = Some(vec![
        layer("scanlines", &[("speed", 6.0)]),
        example("sweep").expect("the library has a sweep"),
    ]);
    theme
}

#[test]
fn original_and_paper_lay_no_screen_effect() {
    for name in ["original", "paper"] {
        let theme = seeddesk_ui::appearance::theme::named(name).expect("it ships");
        let _restore = adopting(theme, |_| {});
        assert_eq!(composed().appearance.gpu_scene.effect, None, "{name}");
    }
}

#[test]
fn a_theme_s_effect_reaches_the_broker_as_the_program_its_layers_write() {
    for name in effect::gallery_names() {
        let theme = gallery_theme(&name).expect("every gallery name makes a theme");
        let layers = theme
            .effect
            .clone()
            .expect("a gallery theme lays an effect");
        let _restore = adopting(theme, |_| {});
        let state = composed();
        let sent = state
            .appearance
            .gpu_scene
            .effect
            .clone()
            .expect("the theme's effect is sent");
        let program = effect::program(&layers, false)
            .expect("the layers are valid")
            .expect("the layers draw");
        assert_eq!(sent.source, program.source, "{name}");
        assert_eq!(sent.parameters, program.parameters, "{name}");
        state
            .appearance
            .gpu_scene
            .validate(&state.windows, &state.outputs)
            .expect("the broker adopts the effect");
    }
}

#[test]
fn under_reduce_motion_the_effect_holds_still_and_a_layer_that_only_moves_is_left_out() {
    let layers = moving().effect.expect("it lays an effect");
    {
        let _restore = adopting(moving(), |_| {});
        let sent = composed()
            .appearance
            .gpu_scene
            .effect
            .clone()
            .expect("it moves");
        assert!(sent.source.contains("time_seconds"));
    }
    let _restore = adopting(moving(), |snapshot| {
        snapshot.preferences.reduced_motion = true;
    });
    let sent = composed()
        .appearance
        .gpu_scene
        .effect
        .clone()
        .expect("the lines stay, held still");
    let still = effect::program(&layers, true).unwrap().unwrap();
    assert_eq!(sent.source, still.source);
    for uniform in effect::MOVING_UNIFORMS {
        assert!(!sent.source.contains(uniform), "{uniform} keeps it drawing");
    }
    drop(_restore);
    let _restore = adopting(gallery_theme("effect-sweep").unwrap(), |snapshot| {
        snapshot.preferences.reduced_motion = true;
    });
    assert_eq!(composed().appearance.gpu_scene.effect, None);
}

#[test]
fn turning_screen_effects_off_or_high_contrast_on_clears_the_effect() {
    let theme = gallery_theme("effect-layers").unwrap();
    {
        let _restore = adopting(theme.clone(), |_| {});
        assert!(composed().appearance.gpu_scene.effect.is_some());
    }
    {
        let _restore = adopting(theme.clone(), |snapshot| {
            snapshot.preferences.screen_effects = false;
        });
        assert_eq!(composed().appearance.gpu_scene.effect, None);
    }
    let _restore = adopting(theme, |snapshot| {
        snapshot.preferences.high_contrast = true;
    });
    assert_eq!(composed().appearance.gpu_scene.effect, None);
}

#[test]
fn choosing_another_theme_replaces_or_clears_the_effect_at_the_next_composition() {
    let mut state = composed();
    {
        let _restore = adopting(gallery_theme("effect-vignette").unwrap(), |_| {});
        refresh_scene(&mut state);
        let vignette = state.appearance.gpu_scene.effect.clone().unwrap();
        drop(_restore);
        let _restore = adopting(gallery_theme("effect-grain").unwrap(), |_| {});
        refresh_scene(&mut state);
        let grain = state.appearance.gpu_scene.effect.clone().unwrap();
        assert_ne!(vignette, grain);
    }
    let _restore = adopting(Theme::original(), |_| {});
    refresh_scene(&mut state);
    assert_eq!(state.appearance.gpu_scene.effect, None);
}

#[test]
fn on_battery_a_moving_effect_holds_still_and_on_mains_power_it_moves_again() {
    let layers = moving().effect.expect("it lays an effect");
    let _restore = adopting(moving(), |_| {});
    let mut state = ticked_desk_state();
    state.power.on_battery = Some(true);
    refresh_scene(&mut state);
    let sent = state
        .appearance
        .gpu_scene
        .effect
        .clone()
        .expect("the lines stay, held still");
    assert_eq!(
        sent.source,
        effect::program(&layers, true).unwrap().unwrap().source
    );
    for uniform in effect::MOVING_UNIFORMS {
        assert!(!sent.source.contains(uniform), "{uniform} keeps it drawing");
    }
    // A machine whose power source nobody knows is not taken for one on
    // battery.
    for source in [Some(false), None] {
        state.power.on_battery = source;
        refresh_scene(&mut state);
        let sent = state.appearance.gpu_scene.effect.clone().expect("it moves");
        assert!(sent.source.contains("time_seconds"), "{source:?}");
    }
}
