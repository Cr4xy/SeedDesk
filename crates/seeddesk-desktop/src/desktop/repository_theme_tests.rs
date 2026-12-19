use super::*;
use visual::theme::{
    repository::{self, AvailableThemes, RepositoryTheme, RepositoryThemes},
    Color, ThemeName,
};

struct Restore(std::sync::Arc<AvailableThemes>, visual::Snapshot);
impl Drop for Restore {
    fn drop(&mut self) {
        repository::adopt_available(self.0.clone());
        visual::adopt(self.1.clone());
    }
}
fn themes(panel: u32) -> std::sync::Arc<AvailableThemes> {
    let mut theme = visual::theme::Theme::original();
    theme.name = "paper".into();
    theme.palette.shell.panel = Color::from_argb(panel);
    let entries = RepositoryThemes {
        schema: repository::CATALOGUE_SCHEMA,
        themes: vec![RepositoryTheme {
            request: None,
            repository: "example-assets".into(),
            id: "paper".into(),
            commit: "a".repeat(40),
            theme,
        }],
    };
    std::sync::Arc::new(AvailableThemes::of(&entries, None))
}

#[test]
fn live_repository_theme_publication_changes_data_without_editing_preferences_and_recovers() {
    let _restore = Restore(repository::available(), visual::current());
    let home = tempfile::tempdir().unwrap();
    let store = Store::new(visual::directory_for_home(home.path()));
    let before = themes(0xff142230);
    repository::adopt_available(before);
    let preferences = visual::Preferences {
        theme: ThemeName::new("repository:example-assets:paper").unwrap(),
        cursor_size: visual::CursorSize::from_percent(200),
        reduced_motion: true,
        ..Default::default()
    };
    store.commit(0, preferences.clone()).unwrap();
    let written = std::fs::read(store.path()).unwrap();
    let old = store.load().unwrap();
    publish_catalogue_themes(&store, themes(0xff263844)).unwrap();
    let new = store.load().unwrap();
    assert_eq!(new.revision, old.revision);
    assert_eq!(new.preferences, preferences);
    assert_eq!(std::fs::read(store.path()).unwrap(), written);
    assert_ne!(
        old.theme, new.theme,
        "the active data is republished at the same preference revision"
    );
    visual::adopt(new.clone());
    assert_eq!(
        visual::theme::current().palette.shell.panel.argb(),
        0xff263844
    );
    publish_catalogue_themes(&store, std::sync::Arc::new(AvailableThemes::default())).unwrap();
    let missing = store.load().unwrap();
    visual::adopt(missing.clone());
    assert_eq!(visual::theme::current().name, "original");
    assert_eq!(missing.preferences, preferences);
    assert!(missing
        .warnings()
        .iter()
        .any(|warning| warning.contains("unavailable")));
    publish_catalogue_themes(&store, themes(0xff263844)).unwrap();
    let restored = store.load().unwrap();
    visual::adopt(restored.clone());
    assert_eq!(
        visual::theme::current().name,
        "repository:example-assets:paper"
    );
    assert_eq!(restored.preferences, preferences);
    assert_eq!(std::fs::read(store.path()).unwrap(), written);
}
