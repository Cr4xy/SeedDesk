/// A picture stays an image to ordinary clients; text-only SeedDesk fields
/// explicitly request its reading. MIME preference order is a client choice,
/// so putting ordinary text after the picture cannot provide this guarantee.
#[test]
fn picture_reading_is_opt_in_and_preserves_image_and_text_pastes() {
    use seeddesk_core::desktop_protocol::{clipboard_conversion_for, derived_clipboard_mime_types};
    use seeddesk_ui::clipboard::preferred_text_mime;

    let policy = desktop_policy();
    let [conversion] = policy.clipboard_conversions.as_slice() else {
        panic!("this desktop must declare exactly one clipboard conversion");
    };
    assert_eq!(conversion.application_id, TEXT_FROM_PICTURE_APPLICATION_ID);
    assert_eq!(
        conversion.source_mime_types,
        PICTURE_CLIPBOARD_MIME_TYPES.map(str::to_owned)
    );
    assert_eq!(conversion.target_mime_types, [PICTURE_TEXT_MIME_TYPE]);
    assert!(conversion.parameters.is_empty());
    validate_policy(&policy).expect("the declared conversion must stay declarable");

    for source in PICTURE_CLIPBOARD_MIME_TYPES {
        let natural = vec![source.to_owned()];
        let derived = derived_clipboard_mime_types(&policy.clipboard_conversions, &natural);
        assert_eq!(derived, [PICTURE_TEXT_MIME_TYPE]);
        let offered = natural.iter().cloned().chain(derived).collect::<Vec<_>>();
        // An unmodified client preferring plain text over images still chooses
        // the original image, regardless of the order the offer arrived in.
        for offered in [offered.clone(), offered.into_iter().rev().collect()] {
            assert_eq!(
                ["text/plain;charset=utf-8", "text/plain", source]
                    .into_iter()
                    .find(|mime| offered.iter().any(|item| item == mime)),
                Some(source)
            );
            assert_eq!(preferred_text_mime(&offered), Some(PICTURE_TEXT_MIME_TYPE));
        }
        assert!(
            clipboard_conversion_for(&policy.clipboard_conversions, &natural, "text/plain")
                .is_none(),
            "ordinary text requests must not start OCR"
        );
        let (_, read) = clipboard_conversion_for(
            &policy.clipboard_conversions,
            &natural,
            PICTURE_TEXT_MIME_TYPE,
        )
        .expect("an opted-in receiver can read the picture");
        assert_eq!(read, source);

        for text in ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"] {
            let mixed = vec![
                source.to_owned(),
                PICTURE_TEXT_MIME_TYPE.to_owned(),
                text.to_owned(),
            ];
            assert_eq!(
                preferred_text_mime(&mixed),
                Some(text),
                "real copied text wins"
            );
        }
    }
    assert!(
        derived_clipboard_mime_types(
            &policy.clipboard_conversions,
            &["text/html".to_owned(), "text/plain".to_owned()]
        )
        .is_empty(),
        "a copy carrying no picture gains nothing"
    );

    let DesktopAction::ReadClipboard { mime_types, .. } = paste_into_menu_query() else {
        panic!("the menu must request its clipboard formats");
    };
    assert_eq!(
        mime_types.last().map(String::as_str),
        Some(PICTURE_TEXT_MIME_TYPE)
    );
    assert!(validate_clipboard_read(&mime_types).is_ok());
    reset_menu_session();
}

/// The program behind that conversion is the repository app which opens no
/// window, so nothing offers it as something to start.
#[test]
fn the_program_that_reads_pictures_is_never_offered_as_something_to_open() {
    let mut reader = catalog_app(TEXT_FROM_PICTURE_APPLICATION_ID, 640, 400);
    reader.title = "Text from Picture".to_owned();
    reader.noninteractive = true;
    let mut notepad = catalog_app("notepad", 960, 680);
    notepad.title = "Notepad".to_owned();
    notepad.open_path = true;
    let _catalog = hold_catalog(vec![reader, notepad]);

    let items = menu_items();
    let catalog_rows = items
        .iter()
        .filter(|item| matches!(item.action, MenuAction::LaunchCatalog(_)))
        .map(|item| (item.name.to_string(), item.action))
        .collect::<Vec<_>>();
    assert!(
        catalog_rows
            .iter()
            .any(|(name, _)| name.as_str() == "Notepad"),
        "an ordinary app is still offered: {catalog_rows:?}"
    );
    assert!(
        !catalog_rows
            .iter()
            .any(|(name, _)| name.contains("Picture")),
        "a program with no window was offered as something to open: {catalog_rows:?}"
    );
    // The place it kept in the catalog is what a launch names it by, so the
    // row that remains must still point at the entry it was built from rather
    // than at whichever entry moved into its place.
    assert_eq!(
        catalog_rows
            .iter()
            .find(|(name, _)| name.as_str() == "Notepad")
            .map(|(_, action)| *action),
        Some(MenuAction::LaunchCatalog(1))
    );

    // The same rule reaches Open With, where a program with no window could
    // never be what a file is opened with either.
    let catalog = catalog_applications();
    let choices = rank_programs(&RankInputs {
        own: &[],
        catalog: &catalog,
        entries: &[],
        unlisted: &[],
        mime_type: "text/plain",
        ancestors: &[],
        fallback: None,
        default: None,
        links: false,
    });
    let offered = choices
        .iter()
        .map(|program| program.program.as_str())
        .collect::<Vec<_>>();
    assert!(
        offered.contains(&"notepad"),
        "an ordinary app is still a choice: {offered:?}"
    );
    assert!(
        !offered.contains(&TEXT_FROM_PICTURE_APPLICATION_ID),
        "a program with no window was offered as a way to open a file: {offered:?}"
    );
}

/// Successful OCR paste is visible in the target field so no notice is shown; empty or failed
/// outcomes report a plain-language reason rather than appearing as a broken clipboard.
#[test]
fn an_empty_or_failed_reading_says_so_and_a_successful_one_says_nothing() {
    let mut state = status_state();
    ordinary_status(&state);

    report_clipboard_conversion(
        &mut state,
        PICTURE_TEXT_MIME_TYPE,
        ClipboardConversionOutcome::Converted,
    );
    assert!(
        feedback(&state).is_none(),
        "the pasted writing is the answer; the desktop does not also announce it"
    );

    for (outcome, expected) in [
        (ClipboardConversionOutcome::Empty, PictureTextNotice::Empty),
        (
            ClipboardConversionOutcome::Failed,
            PictureTextNotice::Failed,
        ),
        (
            ClipboardConversionOutcome::TimedOut,
            PictureTextNotice::TimedOut,
        ),
    ] {
        update_generation_state(&mut state, |generation| generation.feedback = None);
        report_clipboard_conversion(&mut state, PICTURE_TEXT_MIME_TYPE, outcome);
        let notice = feedback(&state).expect("an empty paste is explained");
        assert_eq!(notice.kind, FeedbackKind::PictureText(expected));
        assert_eq!(notice.remaining_micros, VOLUME_NOTICE_MICROS);
        validate_status_feedback(&generation_state(&state))
            .expect("the overlay must stay one a broker would accept");
    }

    // Every one of them says what happened in words a person can act on, and
    // none of them names a media type, a program, or a protocol.
    for notice in [
        PictureTextNotice::Empty,
        PictureTextNotice::Failed,
        PictureTextNotice::TimedOut,
    ] {
        let label = picture_text_notice_label(notice);
        assert!(
            label.contains("picture"),
            "the line must say what it is about: {label:?}"
        );
        for forbidden in ["mime", "text/plain", "conversion", "OCR", "converter"] {
            assert!(
                !label.contains(forbidden),
                "{label:?} uses {forbidden:?}, which is not a word about what happened"
            );
        }
    }

    // A conversion producing something this desktop says nothing about leaves
    // the overlay alone rather than showing a line meant for another one.
    update_generation_state(&mut state, |generation| generation.feedback = None);
    report_clipboard_conversion(&mut state, "image/png", ClipboardConversionOutcome::Failed);
    assert!(feedback(&state).is_none());
}
