//! A theme's reactions on a chat's row: played for what changed while the
//! window runs, never for what the window found when it looked first.

use super::*;
use crate::frontend::headless::HeadlessMutator;
use seeddesk_ui::appearance::theme::ThemeName;
use seeddesk_ui::appearance::{self, Snapshot};

const CHAT: &str = "0000000000000000000000000000c001";

struct Restore(Snapshot);
impl Drop for Restore {
    fn drop(&mut self) {
        appearance::adopt(self.0.clone());
    }
}

fn choosing(theme: &str, reduced_motion: bool) -> Restore {
    let previous = appearance::current();
    let mut snapshot = Snapshot::default();
    snapshot.preferences.theme = ThemeName::new(theme).expect("a theme name");
    snapshot.preferences.reduced_motion = reduced_motion;
    appearance::adopt(snapshot);
    Restore(previous)
}

fn gate_ended(window: &mut HeadlessMutator, index: usize, attempt: u32, suffix: &str) {
    let chat = &mut window.mutator.chats[index].chat;
    chat.messages.push(ChatMessage {
        speaker: Speaker::System,
        text: "The gate finished.".into(),
        item_id: Some(format!(
            "{}{attempt:032x}:{suffix}",
            crate::AUTHORITATIVE_GATE_NOTICE_PREFIX
        )),
        model: None,
        at_unix_ms: Some(1_700_000_000_000),
    });
    chat.invalidate_layout();
}

fn turn(window: &mut HeadlessMutator, by: Duration) {
    window.advance(by);
    window.mutator.react_to_chats();
    window.draw();
}

fn row(window: &HeadlessMutator, index: usize) -> Area {
    Area {
        x: 0,
        y: window
            .mutator
            .chat_row_top(index)
            .expect("the row is shown"),
        width: window.mutator.sidebar_width,
        height: chat_row_height(),
    }
}

#[test]
fn a_chat_s_row_plays_the_theme_s_reaction_to_its_gate_and_then_rests() {
    seeddesk_test_seal::seal_test!();
    for (theme, suffix, label) in [
        ("sci-fi", "succeeded", "sci-fi-gate-passed"),
        ("sci-fi", "failed", "sci-fi-gate-failed"),
        ("paper", "succeeded", "paper-gate-passed"),
        ("paper", "failed", "paper-gate-failed"),
        (
            "conversation-pit",
            "succeeded",
            "conversation-pit-gate-passed",
        ),
    ] {
        let _theme = choosing(theme, false);
        let mut window = HeadlessMutator::open();
        let index = window.store_started_chat(CHAT, "Make the themes playful");
        gate_ended(&mut window, index, 1, "succeeded");
        turn(&mut window, Duration::ZERO);
        let resting = window.window_frame();
        assert!(!window.mutator.chat_reaction_playing(), "{theme}");
        let row = row(&window, index);
        gate_ended(&mut window, index, 2, suffix);
        turn(&mut window, Duration::ZERO);
        assert!(window.mutator.chat_reaction_playing(), "{theme} {suffix}");
        turn(&mut window, Duration::from_millis(300));
        let playing = window.window_frame();
        assert!(
            playing.differing_pixels(&resting, Some(row)) > 0,
            "{theme} plays over the row"
        );
        window.keep_frame(&format!("reaction-{label}"));
        turn(&mut window, Duration::from_secs(2));
        let after = window.window_frame();
        assert!(!window.mutator.chat_reaction_playing());
        assert_eq!(
            after.differing_pixels(&resting, Some(row)),
            0,
            "{theme} leaves the row as it was"
        );
    }
}

#[test]
fn under_original_or_reduced_motion_a_row_plays_nothing() {
    seeddesk_test_seal::seal_test!();
    for (theme, reduced) in [("original", false), ("sci-fi", true)] {
        let _theme = choosing(theme, reduced);
        let mut window = HeadlessMutator::open();
        let index = window.store_started_chat(CHAT, "Keep it plain");
        turn(&mut window, Duration::ZERO);
        gate_ended(&mut window, index, 1, "failed");
        turn(&mut window, Duration::ZERO);
        assert!(!window.mutator.chat_reaction_playing(), "{theme}");
    }
}

/// While a reaction plays the window asks to be drawn again at every refresh
/// of the fastest display it is on, never at a sixty-hertz display's pace.
#[test]
fn a_playing_reaction_is_drawn_at_every_refresh_of_the_window_s_display() {
    seeddesk_test_seal::seal_test!();
    use seeddesk_ui::appearance::motion::adopt_refresh;
    let _theme = choosing("sci-fi", false);
    let mut window = HeadlessMutator::open();
    let index = window.store_started_chat(CHAT, "Make the themes playful");
    turn(&mut window, Duration::ZERO);
    gate_ended(&mut window, index, 1, "succeeded");
    turn(&mut window, Duration::ZERO);
    assert!(window.mutator.chat_reaction_playing());

    let now = seeddesk_core::clock::behaviour();
    for (rate, frame_micros) in [
        (Some(60_000), 16_667),
        (Some(144_000), 6_945),
        (Some(0), 16_667),
        (None, 16_667),
    ] {
        adopt_refresh(rate);
        assert_eq!(
            window.mutator.next_animation_frame(now),
            Some(now + Duration::from_micros(frame_micros)),
            "{rate:?} mHz"
        );
    }

    turn(&mut window, Duration::from_secs(3));
    assert!(!window.mutator.chat_reaction_playing());
    assert_eq!(
        window.mutator.next_animation_frame(now),
        None,
        "a window where nothing moves asks for no frame"
    );
}
