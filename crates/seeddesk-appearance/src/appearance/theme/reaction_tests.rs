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
        let personality = theme
            .reactions
            .notification
            .as_ref()
            .unwrap_or_else(|| panic!("{} gives notifications a personality", theme.name));
        assert_ne!(personality.style, Style::Unknown, "{}", theme.name);
        for event in MutatorEvent::ALL {
            let reaction = theme
                .reactions
                .mutator
                .get(event)
                .unwrap_or_else(|| panic!("{} reacts to {}", theme.name, event.name()));
            assert_ne!(reaction.act, Act::Unknown);
        }
        for event in DesktopEvent::ALL {
            let reaction = theme
                .reactions
                .desktop
                .get(event)
                .unwrap_or_else(|| panic!("{} reacts to {}", theme.name, event.name()));
            assert_ne!(reaction.act, Act::Unknown);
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
        json!({ "desktop": { "volume": { "act": "sweep", "duration_ms": 300 } } });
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
fn an_act_or_a_personality_this_build_does_not_know_reads_and_names_nothing_known() {
    let mut written = paper_written();
    written["reactions"]["notification"]["style"] = json!("hologram");
    written["reactions"]["mutator"]["merged"]["act"] = json!("confetti");
    let theme = read(&written).expect("unknown names still read");
    assert_eq!(
        theme
            .reactions
            .notification
            .map(|personality| personality.style),
        Some(Style::Unknown)
    );
    assert_eq!(
        theme.reactions.mutator.merged.map(|reaction| reaction.act),
        Some(Act::Unknown)
    );
}

#[test]
fn reactions_out_of_bounds_are_refused() {
    let refused = |reactions: Value| {
        let mut written = paper_written();
        written["reactions"] = reactions;
        read(&written).expect_err("refused")
    };
    for duration in [0, MAX_REACTION_MS + 1] {
        refused(json!({ "mutator": { "merged": { "act": "sweep", "duration_ms": duration } } }));
        refused(json!({ "notification": { "style": "cushion", "duration_ms": duration } }));
    }
    for reactions in [
        json!({ "mutator": { "merged": { "act": "sweep", "duration_ms": 900, "pulses": 0 } } }),
        json!({ "mutator": { "merged": {
            "act": "alert", "duration_ms": 2_000, "pulses": MAX_PULSES + 1 } } }),
        json!({ "mutator": { "merged": { "act": "sweep", "duration_ms": 900,
            "colours": ["#000000", "#111111", "#222222", "#333333", "#444444"] } } }),
        json!({ "mutator": { "merged": { "act": "sweep", "duration_ms": 900, "speed": 2 } } }),
        json!({ "mutator": { "merged": { "act": "flash", "duration_ms": 600,
            "sound": { "kind": "bundled", "file": "soft-click", "gain": 0.3 } } } }),
        json!({ "elsewhere": {} }),
    ] {
        refused(reactions);
    }
}

#[test]
fn nothing_pulses_more_than_three_times_a_second() {
    // Three pulses of 330 ms are six changes in a second.
    let mut written = paper_written();
    written["reactions"] = json!({ "mutator": { "gate_failed": {
        "act": "alert", "duration_ms": 990, "pulses": 3 } } });
    assert_err_contains(read(&written), &["three times a second"]);
    // Three pulses of 340 ms are within the bound.
    let mut written = paper_written();
    written["reactions"] = json!({ "mutator": { "gate_failed": {
        "act": "alert", "duration_ms": 1_020, "pulses": 3 } } });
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
        reactions["lock"] = json!({ "act": "sweep", "duration_ms": 300 });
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
