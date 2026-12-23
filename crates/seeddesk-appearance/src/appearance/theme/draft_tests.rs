//! A draft theme: a theme file built into nothing, which the style gallery's
//! fixtures carry as though it were shipped, so a redesign is drawn without
//! compiling anything and exactly as it will be drawn once it ships.

use super::probe::{picture_listed, profiles_listed};
use super::shipped::Carried;
use super::*;
use crate::appearance::TextSize;
use serde_json::Value;

const ACCENTS: [Accent; 3] = [
    Accent::ORIGINAL,
    Accent::from_rgb([200, 40, 120]),
    Accent::from_rgb([250, 250, 210]),
];

fn renamed(file: &str, name: &str, label: &str, panel: Option<&str>) -> &'static str {
    let mut written: Value = serde_json::from_str(file).expect("a shipped file is JSON");
    written["name"] = Value::from(name);
    written["label"] = Value::from(label);
    if let Some(panel) = panel {
        written["palette"]["shell"]["panel"] = Value::from(panel);
    }
    Box::leak(
        serde_json::to_string_pretty(&written)
            .expect("JSON writes")
            .into_boxed_str(),
    )
}

/// Everything a surface draws a theme by, as the build carries it: the
/// themes in the order a person is offered them, and each one parsed and
/// resolved for every accent.
fn drawn(carried: &Carried) -> Vec<(&'static str, Vec<Theme>)> {
    carried
        .themes()
        .iter()
        .map(|shipped| {
            let theme = carried
                .named(shipped.name)
                .expect("every carried theme parses");
            (
                shipped.name,
                ACCENTS
                    .iter()
                    .map(|accent| theme.clone().resolved(*accent))
                    .collect(),
            )
        })
        .collect()
}

#[test]
fn a_shipped_theme_s_own_file_as_a_draft_draws_exactly_as_it_is_built_in() {
    let built_in = Carried::built_in();
    for shipped in SHIPPED {
        let drafted = built_in
            .with_draft(shipped.file)
            .expect("a shipped file is a draft");
        assert_eq!(
            drawn(&drafted),
            drawn(&built_in),
            "{}'s file read as a draft",
            shipped.name
        );
    }
}

#[test]
fn a_new_draft_is_offered_after_the_last_shipped_theme_and_drawn_as_its_file_says() {
    let built_in = Carried::built_in();
    let last = SHIPPED[SHIPPED.len() - 1];
    let file = renamed(last.file, "aurora", "Aurora", Some("#102030"));
    let drafted = built_in.with_draft(file).expect("a new theme is a draft");
    let names: Vec<_> = drafted
        .themes()
        .iter()
        .map(|shipped| shipped.name)
        .collect();
    let mut expected: Vec<_> = SHIPPED.iter().map(|shipped| shipped.name).collect();
    expected.push("aurora");
    assert_eq!(
        names, expected,
        "a draft that replaces no shipped theme stands after them all"
    );
    let theme = drafted.named("aurora").expect("the draft is carried");
    assert_eq!(theme, &Theme::parse(file).expect("the draft parses"));
    assert_eq!(theme.palette.shell.panel, Color::rgb(0x10, 0x20, 0x30));
    let mut copied = built_in.named(last.name).unwrap().clone();
    copied.name = "aurora".into();
    copied.label = "Aurora".into();
    copied.palette.shell.panel = Color::rgb(0x10, 0x20, 0x30);
    for accent in ACCENTS {
        assert_eq!(
            theme.clone().resolved(accent),
            copied.clone().resolved(accent)
        );
    }
    for shipped in SHIPPED {
        assert_eq!(drafted.named(shipped.name), built_in.named(shipped.name));
    }
}

#[test]
fn an_edited_shipped_file_as_a_draft_takes_the_built_in_copy_s_place() {
    let built_in = Carried::built_in();
    let last = SHIPPED.len() - 1;
    let file = renamed(
        SHIPPED[last].file,
        SHIPPED[last].name,
        "Edited",
        Some("#010203"),
    );
    let drafted = built_in
        .with_draft(file)
        .expect("an edited theme is a draft");
    let names: Vec<_> = drafted
        .themes()
        .iter()
        .map(|shipped| shipped.name)
        .collect();
    let shipped: Vec<_> = SHIPPED.iter().map(|shipped| shipped.name).collect();
    assert_eq!(names, shipped, "in its own place, with nothing added");
    let edited = drafted.named(SHIPPED[last].name).unwrap();
    assert_eq!(edited.label, "Edited");
    assert_eq!(edited.palette.shell.panel, Color::rgb(1, 2, 3));
    for shipped in &SHIPPED[..last] {
        assert_eq!(drafted.named(shipped.name), built_in.named(shipped.name));
    }
}

#[test]
fn a_draft_is_refused_where_a_shipped_file_would_be_and_under_a_gallery_name() {
    let built_in = Carried::built_in();
    let mut unknown: Value = serde_json::from_str(SHIPPED[0].file).unwrap();
    unknown["palette"]["shell"]["glimmer"] = Value::from("#ffffff");
    let unknown = Box::leak(unknown.to_string().into_boxed_str());
    let Err(refusal) = built_in.with_draft(unknown) else {
        panic!("a role no theme has is refused");
    };
    assert!(refusal.contains("could not be read"), "{refusal}");
    for name in [probe::NAME, "Shouting"] {
        let file = renamed(SHIPPED[0].file, name, "A name", None);
        assert!(built_in.with_draft(file).is_err(), "{name}");
    }
    assert!(built_in.with_draft("{").is_err());
}

#[test]
fn the_gallery_draws_the_profiles_it_listed_or_every_one() {
    let checked = || {
        TextSize::CHECKED
            .map(|size| (size, false))
            .into_iter()
            .chain([(TextSize::STANDARD, true)])
    };
    assert_eq!(
        profiles_listed(checked(), None),
        checked().collect::<Vec<_>>()
    );
    assert_eq!(
        profiles_listed(checked(), Some("text-100\n")),
        vec![(TextSize::STANDARD, false)]
    );
    assert_eq!(
        profiles_listed(checked(), Some("text-100-contrast\ntext-75\n")),
        vec![(TextSize::CHECKED[0], false), (TextSize::STANDARD, true)]
    );
    assert!(profiles_listed(checked(), Some("")).is_empty());
}

#[test]
fn the_gallery_keeps_the_pictures_it_listed_or_every_one() {
    assert!(picture_listed("bar-text-100", None));
    let listed = "start-menu-text-100.png\nbar-text-100.png\n";
    assert!(picture_listed("bar-text-100", Some(listed)));
    assert!(!picture_listed("bar-text-130", Some(listed)));
    assert!(!picture_listed("bar", Some(listed)));
    assert!(!picture_listed("bar-text-100", Some("")));
}
