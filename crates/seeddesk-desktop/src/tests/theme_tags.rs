//! Tests the ThemeTag wire contract: shipped themes report their name, repository themes report
//! only AssetRepository, and others report unknown across restore and sampled responses.
use super::*;
use seeddesk_core::desktop_protocol::ThemeTag;

fn choosing(theme: &str) -> AppearanceGuard {
    AppearanceGuard::theme(theme, |_| {})
}

fn restored_theme() -> Option<ThemeTag> {
    let response = restore(desk_state());
    let wire = super::wire_response(&mut None, response, None, Vec::new()).unwrap();
    let wire: WireResponse = serde_json::from_slice(&serde_json::to_vec(&wire).unwrap()).unwrap();
    let WireResponse::Restored { theme, .. } = wire else {
        panic!("restore was refused");
    };
    theme
}

fn sampled_theme() -> Option<ThemeTag> {
    let mut wire: WireResponse = serde_json::from_str(r#"{"response":"updated"}"#).unwrap();
    super::with_theme(&mut wire);
    let wire: WireResponse = serde_json::from_slice(&serde_json::to_vec(&wire).unwrap()).unwrap();
    let WireResponse::Updated { theme, .. } = wire else {
        panic!("an update stays an update");
    };
    theme
}

#[test]
fn original_and_paper_are_named_as_the_built_in_themes_they_are() {
    for name in ["original", "paper"] {
        let _theme = choosing(name);
        let expected = Some(ThemeTag::BuiltIn(name.to_owned()));
        assert_eq!(restored_theme(), expected, "{name} on restore");
        assert_eq!(sampled_theme(), expected, "{name} with the samples");
    }
}

#[test]
fn a_repository_theme_is_named_only_as_coming_from_a_repository() {
    let _theme = choosing("repository:private-themes:ocean-night");
    assert_eq!(restored_theme(), Some(ThemeTag::AssetRepository));
    assert_eq!(sampled_theme(), Some(ThemeTag::AssetRepository));
    let encoded = serde_json::to_string(&super::theme_tag()).unwrap();
    for private in ["private-themes", "ocean-night", "repository:"] {
        assert!(
            !encoded.contains(private),
            "the tag carried {private}: {encoded}"
        );
    }
    // Judged by the prefix alone: even a reference no preference could hold
    // says nothing more.
    assert_eq!(
        super::theme_tag_of("repository:Not A Repo"),
        ThemeTag::AssetRepository
    );
}

#[test]
fn a_theme_this_build_does_not_ship_is_unknown() {
    let _theme = choosing("retired-theme");
    assert_eq!(restored_theme(), Some(ThemeTag::Unknown));
    assert_eq!(super::theme_tag_of("Paper"), ThemeTag::Unknown);
    assert_eq!(super::theme_tag_of(""), ThemeTag::Unknown);
}

#[test]
fn the_theme_is_left_off_an_answer_until_its_samples_travel() {
    let mut wire: WireResponse = serde_json::from_str(r#"{"response":"updated"}"#).unwrap();
    let WireResponse::Updated { theme, .. } = &wire else {
        panic!("an update");
    };
    assert_eq!(*theme, None);
    let encoded = serde_json::to_string(&wire).unwrap();
    assert!(!encoded.contains("theme"), "{encoded}");
    super::with_theme(&mut wire);
    assert!(serde_json::to_string(&wire).unwrap().contains("theme"));
}
