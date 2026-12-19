//! The published theme turns with the clock the desktop is given.
use super::*;
use seeddesk_core::clock::harness::HarnessClock;
use seeddesk_ui::appearance::theme::{daylight::Phase, named, Published, ThemeName};

struct Reset;

impl Drop for Reset {
    fn drop(&mut self) {
        PUBLISHED_DAYLIGHT.with(|published| published.set(None));
        SHOWN_DAYLIGHT.with(|shown| shown.set(Step::DAY));
    }
}

fn at(hour: u8, minute: u8) -> WallClockTime {
    WallClockTime {
        year: 2026,
        month: 10,
        day: 20,
        hour,
        minute,
        second: 0,
    }
}

fn published(store: &Store) -> Published {
    Published::read(&std::fs::read(store.theme_path()).unwrap()).unwrap()
}

fn choosing(store: &Store, theme: &str, high_contrast: bool) {
    let revision = store.load().unwrap().revision;
    store
        .commit(
            revision,
            visual::Preferences {
                theme: ThemeName::new(theme).unwrap(),
                high_contrast,
                ..visual::Preferences::default()
            },
        )
        .unwrap();
}

#[test]
fn the_published_palette_turns_with_the_clock_and_is_written_only_when_its_step_moves() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let _clock = HarnessClock::install(directory.path());
    let _reset = Reset;
    let store =
        Store::new(directory.path().join("appearance")).showing(SHOWN_DAYLIGHT.with(Clone::clone));
    choosing(&store, "paper", false);
    let paper = named("paper").unwrap();
    assert!(!paper.daylight.is_empty(), "Paper turns with the day");
    assert_eq!(published(&store).theme.palette, paper.palette);

    follow_daylight_in(&store, at(23, 0));
    let night = paper.clone().at_daylight(Step::at(23, 0)).unwrap();
    assert_eq!(Step::at(23, 0).from, Phase::Night);
    assert_eq!(published(&store).theme.palette, night.palette);
    assert_ne!(night.palette, paper.palette);
    assert!(published(&store).theme.daylight.is_empty());

    // Another minute of the same step writes nothing.
    let written = std::fs::metadata(store.theme_path())
        .unwrap()
        .modified()
        .unwrap();
    std::fs::remove_file(store.theme_path()).unwrap();
    follow_daylight_in(&store, at(23, 1));
    assert!(!store.theme_path().exists(), "{written:?}");
    store.republish_theme().unwrap();
    assert_eq!(published(&store).theme.palette, night.palette);

    // A save at night is published at night too.
    choosing(&store, "paper", false);
    assert_eq!(published(&store).theme.palette, night.palette);

    follow_daylight_in(&store, at(21, 0));
    let between = paper.clone().at_daylight(Step::at(21, 0)).unwrap();
    assert_eq!(published(&store).theme.palette, between.palette);

    follow_daylight_in(&store, at(12, 0));
    assert_eq!(published(&store).theme.palette, paper.palette);
}

#[test]
fn high_contrast_and_a_theme_that_does_not_turn_publish_the_day() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let _clock = HarnessClock::install(directory.path());
    let _reset = Reset;
    let store =
        Store::new(directory.path().join("appearance")).showing(SHOWN_DAYLIGHT.with(Clone::clone));
    choosing(&store, "paper", true);
    follow_daylight_in(&store, at(23, 0));
    assert_eq!(
        published(&store).theme.palette,
        named("paper").unwrap().palette
    );
    choosing(&store, "original", false);
    let before = std::fs::read(store.theme_path()).unwrap();
    follow_daylight_in(&store, at(12, 0));
    assert_eq!(std::fs::read(store.theme_path()).unwrap(), before);
    assert_eq!(published(&store).theme, visual::theme::Theme::original());
}
