//! What a theme's title bars show of their windows, on the manual clock:
//! the trace of the screen a window stands on and the light passing across
//! the bar of the window holding the keyboard — and that Original's bars,
//! and an idle desktop, cost nothing for either.
use super::*;
use seeddesk_core::desktop_protocol::DisplayFrameCount;
use seeddesk_ui::appearance::motion::frame_micros;

fn choosing(theme: &str, reduced_motion: bool) -> AppearanceGuard {
    forget_title_live();
    AppearanceGuard::theme(theme, |snapshot| {
        snapshot.preferences.reduced_motion = reduced_motion;
    })
    .with_cleanup(forget_title_live)
}

fn frames(state: DesktopState, presented: u32) -> DesktopState {
    let display = state.displays[0].name.clone();
    validated_event(
        state,
        DesktopEvent::Frames {
            interval_micros: 1_000_000,
            displays: vec![DisplayFrameCount { display, presented }],
        },
    )
}

fn wake(state: DesktopState, elapsed_micros: u64) -> DesktopState {
    validated_wake(state, elapsed_micros)
}

fn focused() -> DesktopState {
    let mut state = framed_state();
    forget_title_live();
    refresh_scene(&mut state);
    state
}

fn two_framed() -> DesktopState {
    let mut state = framed_state();
    let mut second = state.windows[0].clone();
    second.id = 2;
    second.rectangle.y += 60;
    state.windows.push(second);
    let mut state = migrate_state(state);
    // A generation finding this desktop as it stands passes no light.
    forget_title_live();
    refresh_scene(&mut state);
    state
}

#[test]
fn original_title_bars_show_nothing_of_their_screen_and_never_ask_to_be_woken() {
    let _theme = choosing("original", false);
    let state = focused();
    let before = state.scene.clone();
    let state = frames(state, 60);
    let state = frames(state, 30);
    assert_eq!(state.scene, before);
    let mut state = two_framed();
    state.focused_window = Some(2);
    let _state = validated_event(state, DesktopEvent::StateChanged);
    assert_eq!(title_sweep(2), None);
}

#[test]
fn a_readout_bar_traces_its_screen_and_settles_when_the_screen_stands_still() {
    let _theme = choosing("sci-fi", false);
    let state = focused();
    let resting = state.scene.clone();
    let state = frames(state, 60);
    assert_ne!(state.scene, resting, "a busy second shows on the trace");
    let mut state = state;
    for _ in 0..seeddesk_ui::appearance::skin::MAX_TITLE_ACTIVITY {
        state = frames(state, 0);
    }
    let settled = state.scene.clone();
    let state = frames(state, 0);
    assert_eq!(
        state.scene, settled,
        "a screen standing still redraws no bar for its trace"
    );
}

#[test]
fn a_pass_of_light_crosses_the_bar_of_the_window_taking_the_keyboard_once() {
    let _theme = choosing("sci-fi", false);
    let state = two_framed();
    assert_eq!(
        title_sweep(1),
        None,
        "a window found holding the keyboard passes none"
    );
    let mut state = state;
    state.focused_window = Some(2);
    let mut state = validated_event(state, DesktopEvent::StateChanged);
    assert!(
        title_sweep(2).is_some(),
        "the window taking the keyboard is crossed"
    );
    assert_eq!(title_sweep(1), None, "and no other");
    assert!(state
        .wake_after_micros
        .is_some_and(|wake| wake <= frame_micros()));
    let mut crossed = 0;
    while title_sweep(2).is_some() {
        state = wake(state, frame_micros());
        crossed += frame_micros();
        assert!(crossed <= SWEEP_MICROS + frame_micros());
    }
    let state = wake(state, 1_000_000);
    assert_eq!(
        state.wake_after_micros, None,
        "nothing moving asks for nothing"
    );
}

#[test]
fn reduced_motion_passes_no_light_across_a_bar() {
    let _theme = choosing("sci-fi", true);
    let mut state = two_framed();
    state.focused_window = Some(2);
    let state = validated_event(state, DesktopEvent::StateChanged);
    assert_eq!(title_sweep(2), None);
    assert_eq!(state.wake_after_micros, None);
}
