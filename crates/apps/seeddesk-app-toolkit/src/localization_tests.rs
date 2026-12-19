use crate::{
    document::{Leaving, Question, Unsaved},
    geom::Rect,
    regional::{self, Language, Preferences},
    status_line::{render_parts, MessagePart, Status, Tone, Words},
    text::Text,
};
use seeddesk_app_services::localization::*;
use std::time::Duration;

fn preferences(language: Language) -> Preferences {
    Preferences {
        language,
        ..Preferences::default()
    }
}

#[test]
fn component_catalogs_cover_every_message_and_plural_category() {
    CATALOG.validate().unwrap();
    for language in [Language::English, Language::German] {
        regional::with_preferences(&preferences(language), || {
            for count in [0, 1, 2, 1_000] {
                assert!(!plural("chooser.files", count, &[]).is_empty());
                assert!(!plural("find.matches", count, &[("more", "+")]).is_empty());
            }
        });
    }
}

#[test]
fn retained_status_changes_language_without_extending_expiry_or_touching_detail() {
    let english = preferences(Language::English);
    let german = preferences(Language::German);
    let mut status = Status::<Duration>::new();
    regional::with_preferences(&english, || {
        status
            .say_owned_for(
                owned("Save", &[], None),
                Tone::Success,
                Duration::ZERO,
                Duration::from_secs(5),
            )
            .unwrap()
    });
    regional::with_preferences(&german, || {
        assert!(status.refresh_language().unwrap());
    });
    assert_eq!(status.text(), "Speichern");
    assert_eq!(status.tone(), Some(Tone::Success));
    assert_eq!(
        status.wait(Duration::from_secs(2)),
        Some(Duration::from_secs(3))
    );
    let detail = "extern {count} Grüße\n".repeat(900);
    regional::with_preferences(&english, || {
        status
            .say_owned_with_detail(owned("keyring.refused", &[], None), Tone::Trouble, &detail)
            .unwrap()
    });
    regional::with_preferences(&german, || status.refresh_language().unwrap());
    assert!(status.text().starts_with("Der Schlüsselbund hat"));
    assert!(status.text().ends_with(&detail));
    status.say(Words::plain("external Save {name}"));
    regional::with_preferences(&german, || assert!(!status.refresh_language().unwrap()));
    assert_eq!(status.text(), "external Save {name}");
    assert!(status.descriptor().is_none());
    status.say_for(Words::plain("old"), Duration::ZERO, Duration::from_secs(1));
    assert!(status.reword("alt"));
    assert_eq!(status.wait(Duration::ZERO), Some(Duration::from_secs(1)));
    assert!(status.tick(Duration::from_secs(2)));
    assert!(!status.reword("must not revive"));
}

#[test]
fn live_save_question_preserves_opaque_name_focus_and_keyboard_answers() {
    let english = preferences(Language::English);
    let german = preferences(Language::German);
    let name = "Save {name} Grüße.txt";
    let mut question = regional::with_preferences(&english, || {
        Question::save_changes(name, "picture", Leaving::OpeningAnother)
    });
    let text = Text::new().unwrap();
    question.lay_out(Rect::new(0, 0, 680, 420), &text);
    question.key(crate::keys::Key::Tab, Default::default());
    assert_eq!(question.focused(), 0);
    regional::with_preferences(&german, || {
        assert!(question.refresh_language());
        let placed = question.lay_out(Rect::new(0, 0, 680, 420), &text).clone();
        for (rect, choice) in placed.buttons.iter().zip(question.choices()) {
            assert!(
                rect.width >= text.measure(&choice.label, crate::theme::text_size()),
                "{}",
                choice.label
            );
        }
    });
    assert!(question.title().contains(name));
    assert!(question.message().contains("ein anderes Dokument"));
    assert_eq!(question.focused(), 0);
    assert_eq!(
        question.key(crate::keys::Key::Enter, Default::default()),
        crate::document::question::Outcome::Answered(Unsaved::Discard)
    );
    assert_eq!(
        question.key(crate::keys::Key::Escape, Default::default()),
        crate::document::question::Outcome::Answered(Unsaved::Cancel)
    );
}

#[test]
fn typed_operation_failures_survive_the_actual_task_transport() {
    #[derive(Debug, PartialEq, Eq)]
    struct Failure(String);
    impl From<String> for Failure {
        fn from(value: String) -> Self {
            Self(value)
        }
    }
    let task = crate::saved::OperationTask::<(), Failure>::ready_typed(Err(Failure(
        "owned {name} Grüße".into(),
    )));
    assert_eq!(task.poll(), Some(Err(Failure("owned {name} Grüße".into()))));
    let (send, receive) = std::sync::mpsc::channel();
    let task = crate::saved::OperationTask::<(), Failure>::from_receiver_typed(receive);
    assert_eq!(task.poll(), None);
    drop(send);
    assert_eq!(
        task.poll(),
        Some(Err(Failure(
            "The work in the background stopped before finishing.".into()
        )))
    );
}

#[test]
fn typed_printer_presentation_localizes_without_reinterpreting_legacy_text() {
    let mut printer = seeddesk_printing::Printer {
        name: "Office Save {name}".into(),
        state: "Ready".into(),
        ..Default::default()
    };
    let before = serde_json::to_vec(&printer).unwrap();
    assert!(!String::from_utf8_lossy(&before).contains("state_presentation"));
    let legacy: seeddesk_printing::Printer = serde_json::from_slice(&before).unwrap();
    assert_eq!(legacy.state_presentation, None);
    regional::with_preferences(&preferences(Language::German), || {
        assert_eq!(crate::printing::printer_state(&legacy), "Ready")
    });
    printer.state_presentation = Some(seeddesk_printing::StatePresentation::from_ipp(
        3,
        &["media-empty-error".into()],
        false,
    ));
    regional::with_preferences(&preferences(Language::German), || {
        assert_eq!(
            crate::printing::printer_state(&printer),
            "Bereit. Legen Sie Papier in den Drucker ein."
        )
    });
    assert_eq!(printer.name, "Office Save {name}");
    assert_eq!(printer.state, "Ready");
    let encoded = serde_json::to_vec(&printer).unwrap();
    let decoded: seeddesk_printing::Printer = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(decoded, printer);
}

struct QuestionWindow {
    question: Question<Unsaved>,
    text: Text,
    draft: String,
    answer: Option<Unsaved>,
}
impl crate::shell::Application for QuestionWindow {
    type Fields<'a> = crate::shell::NoFields;
    fn fields(&mut self, _: crate::shell::WindowId) -> Self::Fields<'_> {
        crate::shell::NoFields
    }
    fn paint(&mut self, _: crate::shell::WindowId, frame: &mut crate::shell::Frame<'_>) {
        let (width, height) = frame.logical();
        self.question
            .lay_out(Rect::new(0, 0, width, height), &self.text);
        self.question.paint(&mut frame.canvas(), &self.text);
    }
    fn commands(&self, _: crate::shell::WindowId) -> crate::commands::Table<u32> {
        self.question.commands().map(|index| index as u32)
    }
    fn command(
        &mut self,
        _: &mut crate::shell::Desk<Self>,
        _: crate::shell::WindowId,
        action: u32,
    ) -> bool {
        if let crate::document::question::Outcome::Answered(answer) =
            self.question.command(action as usize)
        {
            self.answer = Some(answer);
        }
        true
    }
    fn key(
        &mut self,
        _: &mut crate::shell::Desk<Self>,
        _: crate::shell::WindowId,
        key: &crate::shell::Key<'_>,
    ) -> bool {
        let press = key.press();
        if let Some(named) = press.named {
            if let crate::document::question::Outcome::Answered(answer) =
                self.question.key(named, press.modifiers)
            {
                self.answer = Some(answer);
            }
        }
        true
    }
    fn appearance_changed(&mut self, _: &mut crate::shell::Desk<Self>, _: bool) {
        self.question.refresh_language();
    }
}

#[test]
fn real_app_window_rebuilds_german_question_and_routes_the_same_save_command() {
    use crate::shell::{test::TestWindow, Window};
    use seeddesk_app_ui::stall::{ApplicationId, SeedDeskComponent};
    let english = preferences(Language::English);
    let german = preferences(Language::German);
    let draft = "Save {count}\nÜbernehmen 👩‍💻\0 user bytes";
    let mut window = regional::with_preferences(&english, || {
        TestWindow::open(
            SeedDeskComponent::Application(ApplicationId::declared("localized-question-probe")),
            Window::new("Question", 760, 480),
            |_, _| QuestionWindow {
                question: Question::save_changes("Save Grüße.txt", "picture", Leaving::Closing),
                text: Text::new().unwrap(),
                draft: draft.into(),
                answer: None,
            },
        )
    });
    let before = window.frame();
    regional::with_preferences(&german, || {
        window.regional_changed(true);
        window.repaint();
    });
    assert_eq!(window.app().question.choices()[2].label, "Speichern");
    assert_ne!(before.pixels, window.frame().pixels);
    assert_eq!(window.app().draft.as_bytes(), draft.as_bytes());
    regional::with_preferences(&german, || {
        window.press_key(crate::keys::Key::Enter);
    });
    assert_eq!(window.app().answer, Some(Unsaved::Save));
    assert_eq!(window.app().draft.as_bytes(), draft.as_bytes());
}

#[test]
fn background_save_retains_owned_failure_and_unbounded_external_detail() {
    use crate::document::{Flow, Kind, SaveError, SaveResult};
    let mut flow = Flow::<crate::document::Nothing>::new(Kind::new(
        "Paint",
        "picture",
        crate::files::Filter::named("Pictures", ["png"]),
        "seeddesk-paint",
    ));
    let script = flow.script_saves_for_test();
    let path = std::path::PathBuf::from("/opaque/Save {name} Grüße.png");
    let detail = "external {name} Grüße\n".repeat(1000);
    let failure = SaveError::Detail(owned("keyring.refused", &[], None), detail.clone());
    let captured = failure.clone();
    let id = flow.save_in_background_message(path.clone(), move |_| Err(captured));
    script.take_resolution().unwrap().finish(Ok(path.clone()));
    assert!(flow.poll_save().is_none());
    script.take_write().unwrap().finish();
    let completed = flow.poll_save().unwrap();
    assert_eq!(completed.id, id);
    assert_eq!(completed.path, path);
    assert_eq!(completed.failure_message, Some(failure.clone()));
    assert_eq!(
        completed.result,
        SaveResult::Failed(failure.render_in(Language::English).unwrap())
    );
    let german = failure.render_in(Language::German).unwrap();
    assert!(german.starts_with("Der Schlüsselbund hat"));
    assert!(german.ends_with(&detail));
    assert!(!flow.saves_pending());
}

#[test]
fn long_question_and_filter_display_values_stay_complete_after_locale_changes() {
    use crate::document::{Question, Recovered};
    let opaque = "�{name} external Grüße".repeat(1500);
    for language in [Language::English, Language::German] {
        regional::with_preferences(&preferences(language), || {
            let question = Question::<Recovered>::recover(&opaque, &opaque, &opaque);
            assert!(question.message().ends_with(&opaque));
            let question = Question::save_changes(&opaque, "picture", Leaving::Closing);
            assert!(question.title().ends_with(&opaque));
        });
    }
}

#[test]
fn timed_owned_detail_retains_source_bytes_and_expiry_across_refresh_and_failure() {
    let detail = "external {name} Grüße\n".repeat(1000);
    let message = owned("keyring.refused", &[], None);
    let mut status = Status::<Duration>::new();
    regional::with_preferences(&preferences(Language::English), || {
        status
            .say_owned_with_detail_for(
                message.clone(),
                Tone::Trouble,
                &detail,
                Duration::ZERO,
                Duration::from_secs(5),
            )
            .unwrap()
    });
    assert_eq!(status.owned_source(), Some((&message, detail.as_str())));
    regional::with_preferences(&preferences(Language::German), || {
        assert!(status.refresh_language().unwrap())
    });
    assert_eq!(
        status.wait(Duration::from_secs(2)),
        Some(Duration::from_secs(3))
    );
    assert_eq!(status.tone(), Some(Tone::Trouble));
    assert!(status.text().ends_with(&detail));
    let before = status.clone();
    let invalid = owned("missing-explicit-message-key", &[], None);
    assert!(status
        .say_owned_with_detail_for(
            invalid,
            Tone::Success,
            "replacement",
            Duration::from_secs(4),
            Duration::from_secs(100)
        )
        .is_err());
    assert_eq!(status, before);
    let (source, raw) = status.owned_source().unwrap();
    let mut copied = Status::<Duration>::new();
    copied
        .say_owned_with_detail_for(
            source.clone(),
            Tone::Trouble,
            raw,
            Duration::ZERO,
            Duration::from_secs(5),
        )
        .unwrap();
    assert_eq!(copied.owned_source(), status.owned_source());
    assert!(status.tick(Duration::from_secs(6)));
    assert!(status.owned_source().is_none());
    assert!(!status.refresh_language().unwrap());
    assert_eq!(status.wait(Duration::from_secs(6)), None);
}

#[test]
fn retained_detail_projection_preserves_source_expiry_and_opaque_bytes() {
    let message = owned("keyring.refused", &[], None);
    let mut status = Status::<Duration>::new();
    regional::with_preferences(&preferences(Language::English), || {
        status
            .say_owned_with_detail_for(
                message.clone(),
                Tone::Trouble,
                "previous detail",
                Duration::ZERO,
                Duration::from_secs(5),
            )
            .unwrap();
    });
    let detail = "The list could not be updated: Save {name} Grüße\n".repeat(1000);
    regional::with_preferences(&preferences(Language::German), || {
        assert!(status.reword_owned_detail(&detail).unwrap());
        assert!(!status.reword_owned_detail(&detail).unwrap());
    });
    assert_eq!(status.owned_source(), Some((&message, detail.as_str())));
    assert_eq!(
        status.text(),
        format!("{}\n{detail}", message.render(Language::German).unwrap())
    );
    assert_eq!(status.tone(), Some(Tone::Trouble));
    assert_eq!(
        status.wait(Duration::from_secs(2)),
        Some(Duration::from_secs(3))
    );
    regional::with_preferences(&preferences(Language::English), || {
        assert!(status.refresh_language().unwrap());
    });
    assert_eq!(status.owned_source(), Some((&message, detail.as_str())));
    assert_eq!(
        status.text(),
        format!("{}\n{detail}", message.render(Language::English).unwrap())
    );
    regional::with_preferences(&preferences(Language::German), || {
        assert!(status.reword_owned_detail("").unwrap());
    });
    assert_eq!(status.owned_source(), Some((&message, "")));
    assert_eq!(status.text(), message.render(Language::German).unwrap());
    assert!(status.tick(Duration::from_secs(6)));
    assert!(!status.reword_owned_detail("must not revive").unwrap());
    assert!(status.is_empty());
    status.say_for(
        Words::plain("external {name} Grüße"),
        Duration::from_secs(10),
        Duration::from_secs(5),
    );
    let before = status.clone();
    assert!(!status.reword_owned_detail("must not replace").unwrap());
    assert_eq!(status, before);
}

#[test]
fn detail_projection_render_failure_leaves_current_notice_intact() {
    static CATALOG: regional::Catalog = regional::Catalog::new(
        "status-detail-output-bound",
        r#"{"heading":"{value}{value}{value}{value}"}"#,
        r#"{"heading":"X{value}{value}{value}{value}"}"#,
    );
    CATALOG.validate().unwrap();
    let value = "x".repeat(4096);
    let message = regional::OwnedMessage::new(&CATALOG, "heading", &[("value", &value)], None);
    let mut status = Status::<Duration>::new();
    regional::with_preferences(&preferences(Language::English), || {
        status
            .say_owned_with_detail_for(
                message,
                Tone::Trouble,
                "previous detail",
                Duration::ZERO,
                Duration::from_secs(5),
            )
            .unwrap();
    });
    let before = status.clone();
    regional::with_preferences(&preferences(Language::German), || {
        assert!(status.reword_owned_detail("new detail").is_err());
    });
    assert_eq!(status, before);
}

#[test]
fn flat_reports_refresh_twenty_messages_keep_large_raw_bytes_and_original_expiry() {
    let message = owned("keyring.refused", &[], None);
    let long = "external Save {name} Grüße\n".repeat(1000);
    let mut parts: Vec<_> = (0..20)
        .map(|index| MessagePart::Owned {
            message: message.clone(),
            detail: if index == 19 {
                long.clone()
            } else {
                format!("external report {index}: {{name}} Grüße")
            },
        })
        .collect();
    parts.push(MessagePart::Raw(long.clone()));
    let mut status = Status::<Duration>::new();
    regional::with_preferences(&preferences(Language::English), || {
        status
            .say_parts_for(
                parts.clone(),
                Tone::Trouble,
                Duration::ZERO,
                Duration::from_secs(5),
            )
            .unwrap();
    });
    assert!(status.owned_source().is_none());
    assert!(status.descriptor().is_none());
    for language in [Language::English, Language::German, Language::English] {
        regional::with_preferences(&preferences(language), || {
            status.refresh_language().unwrap();
            assert!(!status.refresh_language().unwrap());
        });
        let heading = message.render(language).unwrap();
        let mut expected: Vec<_> = (0..19)
            .map(|index| format!("{heading}\nexternal report {index}: {{name}} Grüße"))
            .collect();
        expected.extend([format!("{heading}\n{long}"), long.clone()]);
        assert_eq!(status.text(), expected.join("\n"));
        assert_eq!(render_parts(&parts, language).unwrap(), status.text());
        assert_eq!(
            parts[19].render(language).unwrap(),
            format!("{heading}\n{long}")
        );
        assert_eq!(status.parts_source(), Some(parts.as_slice()));
        assert_eq!(status.tone(), Some(Tone::Trouble));
        assert_eq!(
            status.wait(Duration::from_secs(2)),
            Some(Duration::from_secs(3))
        );
    }
    assert!(status.tick(Duration::from_secs(6)));
    assert!(status.parts_source().is_none());
    assert!(!status.refresh_language().unwrap());
    assert!(status.is_empty());

    status.say_owned(message.clone(), Tone::Success).unwrap();
    status.say_parts(parts.clone(), Tone::Plain).unwrap();
    assert!(status.owned_source().is_none());
    assert_eq!(status.parts_source(), Some(parts.as_slice()));
    assert_eq!(status.wait(Duration::from_secs(999)), None);
    assert!(!status.tick(Duration::from_secs(999)));
    assert!(status.clear());
    assert!(status.parts_source().is_none());

    for overwrite in 0..7 {
        status
            .say_parts_for(
                parts.clone(),
                Tone::Trouble,
                Duration::ZERO,
                Duration::from_secs(5),
            )
            .unwrap();
        match overwrite {
            0 => status.say(Words::quiet("external")),
            1 => status.say_for(
                Words::quiet("external"),
                Duration::ZERO,
                Duration::from_secs(5),
            ),
            2 => status.say_owned(message.clone(), Tone::Plain).unwrap(),
            3 => status
                .say_owned_for(
                    message.clone(),
                    Tone::Plain,
                    Duration::ZERO,
                    Duration::from_secs(5),
                )
                .unwrap(),
            4 => {
                status.reword("external");
            }
            5 => {
                status.clear();
            }
            _ => {
                status.tick(Duration::from_secs(6));
            }
        }
        assert!(status.parts_source().is_none());
    }
    status.say_parts(Vec::new(), Tone::Trouble).unwrap();
    assert!(status.is_empty());
    assert!(status.owned_source().is_none());
    assert!(status.parts_source().is_none());
    assert_eq!(
        render_parts(
            &[
                MessagePart::Raw(String::new()),
                MessagePart::Raw("\n{name} Grüße".into()),
                MessagePart::Raw(String::new())
            ],
            Language::German,
        )
        .unwrap(),
        "\n\n{name} Grüße\n",
    );
}

#[test]
fn flat_report_install_and_refresh_failures_leave_every_source_and_expiry_intact() {
    static CATALOG: regional::Catalog = regional::Catalog::new(
        "flat-status-output-bound",
        r#"{"heading":"{value}{value}{value}{value}"}"#,
        r#"{"heading":"X{value}{value}{value}{value}"}"#,
    );
    CATALOG.validate().unwrap();
    let value = "x".repeat(4096);
    let message = regional::OwnedMessage::new(&CATALOG, "heading", &[("value", &value)], None);
    let mut parts = vec![
        MessagePart::Owned {
            message: owned("keyring.refused", &[], None),
            detail: "external {name} Grüße\n".repeat(1000),
        };
        19
    ];
    parts.push(MessagePart::Owned {
        message,
        detail: "last detail".into(),
    });
    let mut status = Status::<Duration>::new();
    regional::with_preferences(&preferences(Language::English), || {
        status
            .say_parts_for(parts, Tone::Trouble, Duration::ZERO, Duration::from_secs(5))
            .unwrap();
    });
    let before = status.clone();
    regional::with_preferences(&preferences(Language::German), || {
        assert!(status.refresh_language().is_err());
    });
    assert_eq!(status, before);
    let invalid = MessagePart::Owned {
        message: owned("missing-explicit-message-key", &[], None),
        detail: "new detail".into(),
    };
    regional::with_preferences(&preferences(Language::English), || {
        let mut replacement = status.parts_source().unwrap().to_vec();
        replacement.push(invalid);
        assert!(status
            .say_parts(replacement.clone(), Tone::Success)
            .is_err());
        assert_eq!(status, before);
        assert!(status
            .say_parts_for(
                replacement,
                Tone::Success,
                Duration::from_secs(4),
                Duration::from_secs(100)
            )
            .is_err());
    });
    assert_eq!(status, before);
    assert_eq!(
        status.wait(Duration::from_secs(2)),
        Some(Duration::from_secs(3))
    );
}

#[test]
fn shared_catalogs_are_named_alike_where_they_are_installed_and_read() {
    use seeddesk_locale::messages::shared;
    use seeddesk_ui::text_layout::fonts;
    assert_eq!(shared::ASSET, fonts::LOCALE_CATALOGS_ASSET);
    assert_eq!(shared::INSTALLED, fonts::LOCALE_CATALOGS_INSTALLED);
    assert_eq!(shared::DIRECTORY_ENV, fonts::FONT_DIRECTORY_ENV);
    assert_eq!(fonts::FONT_DIRECTORY, "fonts");
    // A checked build embeds the toolkit's shared translations, so its tests
    // validate them like any other added catalog.
    assert!(CATALOG.translated().count() > 0);
    CATALOG.validate().unwrap();
}
