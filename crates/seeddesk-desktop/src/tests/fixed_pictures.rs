// A program whose window shows one picture of a fixed size: Noita, run by
// Steam through Proton, exactly as its X server was observed to describe it.

/// The picture Noita's client states as both of its size bounds, at 1280×720
/// in its X server's device pixels, in the desktop's logical pixels.
const NOITA_PICTURE: WindowSize = WindowSize {
    width: 640,
    height: 360,
};

/// Configures window 1 as Noita's main window with Steam's shared X-server class, main-window
/// title, fixed size, no parent, and Motif-requested title bar.
fn noita_state() -> DesktopState {
    let mut state = arrangement_state();
    let window = &mut state.windows[0];
    window.client_app_id = "steam_app_881100".to_owned();
    window.title = "Noita - Build Jan 25 2025 - 15:55:41".to_owned();
    window.application_id = Some("steam".to_owned());
    window.decoration = WindowDecoration::Server;
    window.size_limits = WindowSizeLimits::bounded(Some(NOITA_PICTURE), Some(NOITA_PICTURE));
    state
}

/// The fit this desktop declares for a picture of `size`: Noita's picture is
/// scaled up as whole blocks of its own pixels, as the game does on Windows,
/// never blended.
fn picture_fit(size: WindowSize) -> Option<WindowContentFit> {
    Some(WindowContentFit {
        client: None,
        source: rect(0, 0, size.width, size.height),
        scaling: ContentScaling::Pixelated,
    })
}

fn noita(state: &DesktopState) -> &DesktopWindow {
    state
        .windows
        .iter()
        .find(|window| window.id == 1)
        .expect("the game's window is never lost")
}

fn answered(state: DesktopState) -> DesktopState {
    let before = state.clone();
    let after = migrate_state(state);
    validate_migration(&before, &after).expect("the broker accepts the answer");
    after
}

#[test]
fn a_fixed_picture_game_takes_its_screen_once_with_its_picture_fitted() {
    let state = answered(noita_state());
    let window = noita(&state);
    assert_eq!(
        window.rectangle, WHOLE_SCREEN,
        "the game is given the whole screen it stands on, bar included"
    );
    assert!(window.presentation.fullscreen);
    assert_eq!(window.presentation.frame, WindowFrame::NONE);
    assert_eq!(
        window.presentation.content_fit,
        picture_fit(NOITA_PICTURE),
        "its stated picture, from the corner, at a size it keeps choosing itself"
    );
    let picture = window
        .presentation
        .content_fit
        .unwrap()
        .picture(WHOLE_SCREEN)
        .unwrap();
    assert_eq!(picture.scale, 3.0);
    assert_eq!((picture.x, picture.width), (0.0, 1920.0));
    assert_eq!((picture.y, picture.height), (0.0, 1080.0));
    assert_eq!(state.focused_window, Some(1));
}

#[test]
fn a_game_taken_out_of_its_screen_stays_out_and_keeps_its_picture_fitted() {
    let state = answered(noita_state());
    let state = arrow(state, DOWN_EVDEV_CODE, false);
    let window = noita(&state);
    assert!(
        !window.presentation.fullscreen,
        "Super+Down leaves fullscreen"
    );
    assert_eq!(
        window.presentation.content_fit,
        picture_fit(NOITA_PICTURE),
        "a smaller window still shows the whole picture rather than a corner of it"
    );
    // Neither another state nor a replaced generation gives the screen back:
    // the decision travels with the generation's own state.
    let state = answered(state);
    assert!(!noita(&state).presentation.fullscreen);
    let reloaded: DesktopState =
        serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
    let state = answered(reloaded);
    assert!(
        !noita(&state).presentation.fullscreen,
        "a reload does not decide again"
    );
    let state = arrow(state, UP_EVDEV_CODE, false);
    let state = arrow(state, UP_EVDEV_CODE, false);
    assert!(noita(&state).presentation.fullscreen);
    let state = arrow(state, DOWN_EVDEV_CODE, false);
    assert!(noita(&state).presentation.maximized);
    assert_eq!(
        noita(&state).presentation.content_fit,
        picture_fit(NOITA_PICTURE),
        "a filled work area shows the picture fitted too"
    );
}

#[test]
fn a_game_switched_to_another_resolution_is_fitted_at_the_new_one_and_left_where_it_is() {
    let state = answered(noita_state());
    let state = arrow(state, DOWN_EVDEV_CODE, false);
    let mut state = answered(state);
    let resolution = WindowSize {
        width: 960,
        height: 540,
    };
    state.windows[0].size_limits = WindowSizeLimits::bounded(Some(resolution), Some(resolution));
    let state = answered(state);
    assert_eq!(
        noita(&state).presentation.content_fit,
        picture_fit(resolution)
    );
    assert!(
        !noita(&state).presentation.fullscreen,
        "a new resolution is not a reason to take the screen again"
    );
}

#[test]
fn a_game_opened_behind_another_window_takes_its_screen_when_it_is_used() {
    let mut state = noita_state();
    state.focused_window = None;
    let state = answered(state);
    assert!(
        !noita(&state).presentation.fullscreen,
        "a game nobody is using covers no screen"
    );
    assert_eq!(
        noita(&state).presentation.content_fit,
        picture_fit(NOITA_PICTURE)
    );
    let mut state = state;
    state.focused_window = Some(1);
    let state = answered(state);
    assert!(noita(&state).presentation.fullscreen);
}

#[test]
fn a_game_takes_the_screen_it_stands_on() {
    let mut state = noita_state();
    state.windows[0].rectangle = rect(2100, 100, 640, 360);
    let state = answered(state);
    assert_eq!(
        noita(&state).rectangle,
        two_screens()[1],
        "the right-hand screen is the one the game was standing on"
    );
}

#[test]
fn a_game_that_asked_for_its_screen_itself_is_not_given_it_twice() {
    let mut state = noita_state();
    fullscreen_window(&mut state, 1);
    let state = answered(state);
    assert!(noita(&state).presentation.fullscreen);
    let state = arrow(state, DOWN_EVDEV_CODE, false);
    let state = answered(state);
    assert!(!noita(&state).presentation.fullscreen);
}

#[test]
fn no_screen_is_given_behind_the_curtain() {
    let mut state = noita_state();
    update_generation_state(&mut state, |generation| {
        generation.lock = Some(Default::default());
    });
    let state = migrate_state(state);
    assert!(!noita(&state).presentation.fullscreen);
}

/// Only the game's own main window qualifies. Wine's helper windows share
/// its class, a dialog states its parent, another program states another
/// class, and an ordinary fixed-size dialog of any program is just a window.
#[test]
fn only_the_main_window_of_a_named_program_is_fitted_or_given_a_screen() {
    let ordinary = |change: &dyn Fn(&mut DesktopWindow)| {
        let mut state = noita_state();
        change(&mut state.windows[0]);
        let state = answered(state);
        let window = noita(&state);
        assert_eq!(window.presentation.content_fit, None, "{:?}", window.title);
        assert!(!window.presentation.fullscreen, "{:?}", window.title);
        assert_eq!(window.rectangle, FLOATING);
    };
    ordinary(&|window| window.client_app_id = "steam_app_1145360".to_owned());
    ordinary(&|window| window.title = "Default IME".to_owned());
    ordinary(&|window| window.title = String::new());
    ordinary(&|window| window.size_limits = WindowSizeLimits::default());
    ordinary(&|window| {
        window.size_limits = WindowSizeLimits::bounded(
            Some(NOITA_PICTURE),
            Some(WindowSize {
                width: 1280,
                height: 720,
            }),
        );
    });
    ordinary(&|window| {
        window.client_app_id = "org.example.Calculator".to_owned();
        window.title = "Noita".to_owned();
    });

    let mut state = noita_state();
    let mut dialog = state.windows[0].clone();
    dialog.id = 2;
    dialog.parent = Some(1);
    dialog.title = "Noita - Error".to_owned();
    state.windows.push(dialog);
    let state = answered(state);
    let dialog = state.windows.iter().find(|window| window.id == 2).unwrap();
    assert_eq!(dialog.presentation.content_fit, None);
    assert!(!dialog.presentation.fullscreen);
}
