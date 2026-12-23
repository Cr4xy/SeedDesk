use super::reactions::*;
use super::sounds::Sound;
use super::tests::{assert_err_contains, choosing, mutate_published, shipped_themes};
use super::{named, Published, Theme, ORIGINAL_NAME, SHIPPED};
use serde_json::{json, Value};

fn paper_written() -> Value {
    serde_json::from_str(
        SHIPPED
            .iter()
            .find(|shipped| shipped.name == "paper")
            .expect("Paper ships")
            .file,
    )
    .expect("Paper reads")
}

fn read(written: &Value) -> Result<Theme, String> {
    Theme::parse(&written.to_string())
}

fn published_named(name: &str) -> Published {
    Published::of(&choosing(name).preferences)
}

/// A reaction's recipe that draws its box in its main colour throughout.
fn filled() -> Value {
    json!({ "steps": [{ "draw": [{ "fill": { "color": "main" } }] }] })
}

/// A personality's recipe that lays the card's main colour over it once it has landed.
fn laid_over() -> Value {
    json!({ "over": [{ "draw": [{ "fill": { "color": "main" } }] }] })
}

#[test]
fn original_reacts_to_nothing_and_writes_no_reactions() {
    let original = Theme::original();
    assert!(original.reactions.is_empty());
    let written: Value = serde_json::from_str(SHIPPED[0].file).expect("Original reads");
    assert_eq!(written["name"], ORIGINAL_NAME);
    assert!(written.get("reactions").is_none());
    assert!(serde_json::to_value(&original)
        .expect("a theme writes down")
        .get("reactions")
        .is_none());
}

#[test]
fn every_other_shipped_theme_reacts_with_a_personality_and_every_event() {
    for theme in shipped_themes()
        .into_iter()
        .filter(|theme| theme.name != ORIGINAL_NAME)
    {
        assert!(
            theme.reactions.notification.is_some(),
            "{} gives notifications a personality",
            theme.name
        );
        for event in MutatorEvent::ALL {
            assert!(
                theme.reactions.mutator.get(event).is_some(),
                "{} reacts to {}",
                theme.name,
                event.name()
            );
        }
        for event in DesktopEvent::ALL {
            assert!(
                theme.reactions.desktop.get(event).is_some(),
                "{} reacts to {}",
                theme.name,
                event.name()
            );
        }
    }
}

#[test]
fn a_theme_without_reactions_reads_as_one_reacting_to_nothing() {
    let mut written = paper_written();
    written
        .as_object_mut()
        .expect("a theme is an object")
        .remove("reactions");
    let theme = read(&written).expect("reactions are optional");
    assert!(theme.reactions.is_empty());
    written["reactions"] =
        json!({ "desktop": { "volume": { "duration_ms": 300, "recipe": filled() } } });
    let theme = read(&written).expect("one reaction alone reads");
    assert!(theme.reactions.notification.is_none());
    assert!(theme.reactions.mutator.is_empty());
    assert_eq!(
        theme
            .reactions
            .desktop
            .volume
            .as_ref()
            .map(|reaction| reaction.pulses),
        Some(1)
    );
}

#[test]
fn reactions_out_of_bounds_are_refused() {
    let reading = |reactions: Value| {
        let mut written = paper_written();
        written["reactions"] = reactions;
        read(&written)
    };
    // Paper's merged reaction, with these fields written over it.
    let merged = |changed: Value| {
        let mut reaction = json!({ "duration_ms": 900, "recipe": filled() });
        for (key, value) in changed.as_object().expect("an object") {
            reaction[key] = value.clone();
        }
        json!({ "mutator": { "merged": reaction } })
    };
    reading(merged(json!({}))).expect("within the bounds");
    for duration in [0, MAX_REACTION_MS + 1] {
        assert_err_contains(
            reading(merged(json!({ "duration_ms": duration }))),
            &["1 to"],
        );
        assert_err_contains(
            reading(json!({ "notification": { "duration_ms": duration, "recipe": laid_over() } })),
            &["1 to"],
        );
    }
    for (reactions, told) in [
        (merged(json!({ "pulses": 0 })), "pulses"),
        (
            merged(json!({ "duration_ms": 2_000, "pulses": MAX_PULSES + 1 })),
            "pulses",
        ),
        (
            merged(json!({
                "colours": ["#000000", "#111111", "#222222", "#333333", "#444444"] })),
            "colours",
        ),
        (merged(json!({ "speed": 2 })), "speed"),
        (
            merged(json!({
                "sound": { "kind": "bundled", "file": "soft-click", "gain": 0.3 } })),
            "sound",
        ),
        (json!({ "elsewhere": {} }), "elsewhere"),
    ] {
        assert_err_contains(reading(reactions), &[told]);
    }
}

#[test]
fn nothing_pulses_more_than_three_times_a_second() {
    // Three pulses of 330 ms are six changes in a second.
    let mut written = paper_written();
    written["reactions"] = json!({ "mutator": { "gate_failed": {
        "duration_ms": 990, "pulses": 3, "recipe": filled() } } });
    assert_err_contains(read(&written), &["three times a second"]);
    // Three pulses of 340 ms are within the bound.
    let mut written = paper_written();
    written["reactions"] = json!({ "mutator": { "gate_failed": {
        "duration_ms": 1_020, "pulses": 3, "recipe": filled() } } });
    read(&written).expect("within the bound");
    // No theme opts out of the bound: a file naming accessibility opt-outs
    // is refused like one naming any field a theme does not have.
    written["accessibility_opt_outs"] = json!({ "flashing": true });
    assert_err_contains(read(&written), &["accessibility_opt_outs"]);
}

#[test]
fn a_published_theme_carries_its_reactions_to_every_reader() {
    let published = published_named("sci-fi");
    assert!(!published.theme.reactions.is_empty());
    let read = Published::read(&published.to_bytes().expect("it writes")).expect("it reads");
    assert_eq!(read.theme.reactions, published.theme.reactions);
}

#[test]
fn a_published_reaction_this_build_cannot_read_is_left_out_alone() {
    let published = published_named("paper");
    let read = mutate_published(&published, |document| {
        let reactions = &mut document["theme"]["reactions"];
        reactions["mutator"]["merged"]["wobble"] = json!(3);
        reactions["desktop"]["volume"]["duration_ms"] = json!(-1);
        reactions["lock"] = json!({ "duration_ms": 300, "recipe": filled() });
    })
    .expect("it reads");
    let paper = named("paper").expect("Paper ships").reactions;
    assert_eq!(read.theme.reactions.mutator.merged, None);
    assert_eq!(read.theme.reactions.desktop.volume, None);
    assert_eq!(
        read.theme.reactions.mutator.gate_passed,
        paper.mutator.gate_passed
    );
    assert_eq!(read.theme.reactions.notification, paper.notification);
}

#[test]
fn a_published_theme_without_reactions_reacts_to_nothing_whatever_this_build_s_copy_does() {
    let read = mutate_published(&published_named("sci-fi"), |document| {
        document["theme"]
            .as_object_mut()
            .expect("a theme is an object")
            .remove("reactions");
    })
    .expect("it reads");
    assert!(read.theme.reactions.is_empty());
}

#[test]
fn only_paper_sounds_its_personality_and_every_shipped_sound_is_bounded() {
    for theme in shipped_themes() {
        let sound = theme
            .reactions
            .notification
            .as_ref()
            .map_or(&Sound::Silent, |personality| &personality.sound);
        assert_eq!(!sound.is_silent(), theme.name == "paper", "{}", theme.name);
        let rendered = sound.render().expect("it renders");
        assert_eq!(rendered, sound.render().expect("again"));
    }
}
