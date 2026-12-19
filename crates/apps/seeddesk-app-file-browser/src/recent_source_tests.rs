//! Browser integration of a retained, deliberately withheld document source.
#[test]
fn withheld_recent_reader_keeps_one_owner_across_repeated_open_and_cancel() {
    seeddesk_app_documents::document::test_support::withheld_recent_reader_keeps_one_owner_across_repeated_open_and_cancel_case(|place| {
        let mut chooser=crate::chooser::Chooser::new(crate::text::Text::new().unwrap(),
            crate::chooser::Purpose::Open, "/".into(), "/".into());
        chooser.offer_place(place);
        chooser.show_place(0);
        assert!(chooser.showing_place().is_some(), "the chooser exists while its recent reader is withheld");
        Box::new(chooser)
    });
}
