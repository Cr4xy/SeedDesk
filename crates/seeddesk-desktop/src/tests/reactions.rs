//! A theme's reactions on the desktop, on the manual clock: a notification's
//! personality and the flourishes played for events of the machine.
use super::*;
use seeddesk_ui::appearance::theme::named;
use seeddesk_ui::appearance::Snapshot;

fn choosing(theme: &str, change: impl FnOnce(&mut Snapshot)) -> AppearanceGuard {
    AppearanceGuard::theme(theme, |snapshot| {
        snapshot.preferences.reduced_motion = false;
        snapshot.preferences.high_contrast = false;
        snapshot.preferences.screen_effects = true;
        change(snapshot);
    })
}

fn woken(state: DesktopState, elapsed_micros: u64) -> DesktopState {
    validated_wake(state, elapsed_micros)
}

fn desktop() -> DesktopState {
    let mut state = click_focus_state();
    state.pointer = Point { x: 500.0, y: 120.0 };
    refresh_scene(&mut state);
    state
}

fn personality_timing(theme: &str) -> (u64, u64) {
    let theme = named(theme).expect("it ships");
    let arrival = theme
        .motion
        .notification
        .map_or(0, |reveal| reveal.transition().duration_micros());
    let personality = theme
        .reactions
        .notification
        .expect("it gives notifications a personality");
    (arrival, personality.duration_micros())
}

fn solids_over(state: &DesktopState, area: Rect) -> Vec<SolidSceneElement> {
    let area = SceneRect::from_logical(area);
    state
        .scene
        .iter()
        .filter(|solid| solid.rectangle.overlaps(area))
        .cloned()
        .collect()
}

#[test]
fn a_transmission_types_its_words_in_once_its_card_lands_and_then_asks_for_nothing() {
    let _theme = choosing("sci-fi", |_| {});
    let (arrival, playing) = personality_timing("sci-fi");
    let mut state = desktop();
    add_notification(&mut state, published_notification(1, "Incoming", &[]), true);
    refresh_scene(&mut state);
    let card = notification_popup_layouts(&state)[0].card.panel;
    // On its way the broker moves the card, which holds its words hidden
    // itself: nothing is drawn beside it, and the desktop wakes by the time
    // it lands.
    assert!(motion_wake().is_some_and(|wake| wake <= arrival));
    let state = woken(state, arrival);
    assert_eq!(
        motion_wake(),
        Some(seeddesk_ui::appearance::motion::frame_micros()),
        "landed, it types frame by frame"
    );
    let typing = solids_over(&state, card);
    let state = woken(state, playing / 2);
    assert_ne!(solids_over(&state, card), typing, "the words come out");
    let state = woken(state, playing);
    assert_eq!(
        motion_wake(),
        None,
        "once it has played nothing is asked for"
    );
    let done = solids_over(&state, card);
    // What stands then is the card as Sci-Fi draws one without any
    // personality, every word in its place.
    let _still = choosing("sci-fi", |snapshot| {
        snapshot.preferences.reduced_motion = true
    });
    let mut plain = state.clone();
    refresh_scene(&mut plain);
    assert_eq!(solids_over(&plain, card), done);
}

#[test]
fn under_reduced_motion_or_high_contrast_a_notification_arrives_without_its_personality() {
    for change in [
        (|snapshot: &mut Snapshot| snapshot.preferences.reduced_motion = true) as fn(&mut Snapshot),
        |snapshot| snapshot.preferences.high_contrast = true,
        |snapshot| snapshot.preferences.screen_effects = false,
    ] {
        let _theme = choosing("conversation-pit", change);
        let mut state = desktop();
        add_notification(&mut state, published_notification(1, "Hello", &[]), true);
        refresh_scene(&mut state);
        let (arrival, _) = personality_timing("conversation-pit");
        woken(state, arrival.max(1));
        assert_ne!(
            motion_wake(),
            Some(seeddesk_ui::appearance::motion::frame_micros()),
            "no personality plays frame by frame"
        );
    }
}

#[test]
fn a_sticky_note_sounds_its_thwap_and_only_while_event_sounds_are_on() {
    for (event_sounds, heard) in [(true, vec!["notification"]), (false, vec![])] {
        let _theme = choosing("paper", |snapshot| {
            snapshot.preferences.event_sounds = event_sounds;
        });
        let before = sound::played().len();
        let mut notifications = NotificationState::default();
        notifications.accept(
            crate::notifications::NotificationEvent::Notify {
                notification: published_notification(1, "Pinned", &[]),
                fresh: true,
            },
            0,
            None,
            false,
            false,
            false,
        );
        assert_eq!(sound::played()[before..], heard);
    }
}

#[test]
fn original_reacts_to_nothing() {
    let _theme = choosing("original", |_| {});
    let mut state = desktop();
    add_notification(&mut state, published_notification(1, "Plain", &[]), true);
    refresh_scene(&mut state);
    assert_eq!(motion_wake(), None);
    assert!(matches!(
        capture_action(7, output()),
        DesktopAction::SetClipboard { .. }
    ));
    assert_eq!(reactions_playing(), 0);
}

#[test]
fn a_screenshot_plays_on_the_screen_alone_and_is_gone_once_played() {
    let _theme = choosing("sci-fi", |_| {});
    let mut state = desktop();
    let region = rect(200, 150, 400, 300);
    let before = solids_over(&state, region);
    let capture_before = state.appearance.gpu_scene.capture.clone();
    assert!(matches!(
        capture_action(7, region),
        DesktopAction::SetClipboard { .. }
    ));
    assert_eq!(reactions_playing(), 1);
    refresh_scene(&mut state);
    assert_ne!(
        solids_over(&state, region),
        before,
        "the shutter scans the region"
    );
    assert_eq!(
        state.appearance.gpu_scene.capture, capture_before,
        "a screenshot never shows it"
    );
    assert_eq!(
        motion_wake(),
        Some(seeddesk_ui::appearance::motion::frame_micros())
    );
    let screenshot = named("sci-fi")
        .expect("Sci-Fi ships")
        .reactions
        .desktop
        .screenshot
        .expect("Sci-Fi reacts to screenshots");
    let state = woken(state, screenshot.duration_micros());
    assert_eq!(reactions_playing(), 0);
    assert_eq!(motion_wake(), None);
    assert_eq!(solids_over(&state, region), before);
}

#[test]
fn a_burst_of_events_plays_at_most_eight_reactions() {
    let _theme = choosing("paper", |_| {});
    for _ in 0..20 {
        capture_action(7, output());
    }
    assert_eq!(reactions_playing(), 8);
}

/// Every shipped theme's personality and screenshot reaction, part of the
/// way through, each drawing something the resting desktop does not, and
/// kept as a picture when the style gallery asks for pictures.
#[test]
fn every_theme_s_reactions_draw_part_of_the_way_through() {
    for theme in ["sci-fi", "paper", "conversation-pit"] {
        let _theme = choosing(theme, |_| {});
        let (arrival, playing) = personality_timing(theme);
        let mut state = desktop();
        let resting = state.scene.clone();
        add_notification(
            &mut state,
            published_notification(1, "Your build is ready", &[]),
            true,
        );
        refresh_scene(&mut state);
        let mut state = woken(state, arrival);
        for step in 1..=2 {
            state = woken(state, playing / 4);
            assert_ne!(state.scene, resting, "{theme}");
            super::style_gallery::keep_scene(
                &state,
                &format!("reaction-{theme}-notification-{step}"),
            );
        }
        let region = rect(160, 140, 520, 340);
        capture_action(7, region);
        refresh_scene(&mut state);
        let screenshot = named(theme)
            .expect("it ships")
            .reactions
            .desktop
            .screenshot
            .expect("it reacts to screenshots");
        let state = woken(state, screenshot.duration_micros() / 3);
        super::style_gallery::keep_scene(&state, &format!("reaction-{theme}-screenshot"));
    }
}
