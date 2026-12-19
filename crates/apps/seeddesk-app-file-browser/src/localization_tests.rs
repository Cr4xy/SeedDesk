//! The browser's and its chooser's words follow the person's language while
//! names and filter bytes stay exactly what they were.
use crate::{
    geom::Rect,
    regional::{self, Language, Preferences},
    text::Text,
};

fn preferences(language: Language) -> Preferences {
    Preferences {
        language,
        ..Preferences::default()
    }
}

#[test]
fn picker_live_words_and_file_dialog_geometry_keep_names_and_filter_bytes() {
    let directory = crate::test_support::Directory::new("german-picker");
    let path = directory.join("Save Grüße {name}.txt");
    let mut browser = crate::app::App::new(
        Text::new().unwrap(),
        directory.path.clone(),
        directory.path.clone(),
    );
    browser.finish_fixture_listing();
    let mut chooser = crate::chooser::Chooser::in_window(browser, crate::chooser::Purpose::Save);
    chooser.offer(vec![crate::files::Filter::named(
        "External *.txt Save",
        ["txt"],
    )]);
    chooser.suggest(path.file_name().unwrap().to_str().unwrap());
    let english = preferences(Language::English);
    let german = preferences(Language::German);
    regional::with_preferences(&english, || assert_eq!(chooser.heading(), "Save as"));
    regional::with_preferences(&german, || {
        let layout = chooser.lay_out(Rect::new(0, 0, 760, 480)).clone();
        assert_eq!(chooser.heading(), "Speichern unter");
        assert_eq!(chooser.verb(), "Speichern");
        assert!(
            layout.confirm.width
                >= chooser
                    .browser
                    .text
                    .measure(chooser.verb(), crate::theme::text_size())
        );
        assert!(layout.cancel.right() <= layout.confirm.x);
        assert_eq!(chooser.filters()[0].label, "External *.txt Save");
        assert_eq!(
            chooser.name.text(),
            path.file_name().unwrap().to_str().unwrap()
        );
        let picker = crate::date_picker::Picker::new(crate::date_picker::Kind::Date);
        assert_eq!(picker.words().today, "Heute");
    });
    regional::with_preferences(&english, || assert_eq!(chooser.heading(), "Save as"));
    assert_eq!(chooser.name.text(), "Save Grüße {name}.txt");
}
