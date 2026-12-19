use super::*;
use crate::shared::regional::{self, Language, Preferences};

struct Cached;
impl Model for Cached {
    fn view(&self) -> View {
        View {
            title: crate::localization::text("Save changes?").into(),
            rows: vec![
                Row::field(
                    "draft",
                    crate::shared::localization::text("Name"),
                    "model value",
                ),
                Row::button("save", crate::shared::localization::text("Save"), true),
            ],
            notice: None,
        }
    }
    fn refresh(&mut self) {
        panic!("locale rebuild must not reread the service")
    }
    fn action(&mut self, _: Action) {
        panic!("locale rebuild must not issue an action")
    }
    fn unsaved(&self) -> Option<UnsavedForm> {
        Some(UnsavedForm {
            what: "the example settings".into(),
            save: "save".into(),
        })
    }
}

#[test]
fn form_cached_presentation_rebuild_preserves_draft_selection_focus_and_pending_serial() {
    crate::localization::CATALOG.validate().unwrap();
    let english = Preferences {
        language: Language::English,
        ..Default::default()
    };
    let german = Preferences {
        language: Language::German,
        ..Default::default()
    };
    let model = Cached;
    let (request, _requests) = mpsc::sync_channel(32);
    let replies = Arc::new(Shared::new(None));
    let mut app = regional::with_preferences(&english, || {
        App::from_view(
            Text::new().unwrap(),
            model.view(),
            model.unsaved(),
            Style::WINDOW,
            request,
            replies,
            Arc::new(AtomicBool::new(false)),
        )
    });
    let draft = "External Save {count} Grüße 👩‍💻";
    app.fields.get_mut("draft").unwrap().set(draft);
    app.fields.get_mut("draft").unwrap().select_all();
    app.focus = Some("draft".into());
    app.sequence = 9;
    app.busy = Some(9);
    app.leaving.ask();
    app.leaving
        .question_mut()
        .unwrap()
        .key(crate::shared::keys::Key::Tab, Default::default());
    regional::with_preferences(&german, || app.appearance_changed());
    let preferences = app
        .presentation_request
        .update(Option::take)
        .expect("rebuild queued");
    let reply = presentation_reply(&model, 0, &preferences);
    let (_, view, unsaved) = reply;
    regional::with_preferences(&german, || app.rebuild_presentation(view, unsaved));
    assert_eq!(app.view.rows[1].label, "Speichern");
    assert_eq!(app.fields["draft"].text().as_bytes(), draft.as_bytes());
    assert_eq!(app.fields["draft"].selected(), draft);
    assert_eq!(app.focus.as_deref(), Some("draft"));
    assert_eq!(app.sequence, 9);
    assert_eq!(app.busy, Some(9));
    assert_eq!(app.leaving.question().unwrap().focused(), 0);
    assert_eq!(
        app.leaving.question().unwrap().choices()[0].label,
        "Nicht speichern"
    );
}

#[test]
fn retained_form_wait_message_changes_language_without_answering_or_restarting_save() {
    let english = Preferences {
        language: Language::English,
        ..Default::default()
    };
    let german = Preferences {
        language: Language::German,
        ..Default::default()
    };
    let mut leaving = Leaving::default();
    regional::with_preferences(&english, || {
        leaving
            .wait_for_message(
                4,
                crate::shared::localization::owned("Finding printers…", &[], None),
            )
            .unwrap()
    });
    regional::with_preferences(&german, || assert!(leaving.refresh_language()));
    assert!(leaving.waiting());
    assert_eq!(
        leaving.question().unwrap().message(),
        "Drucker werden gesucht…"
    );
    assert_eq!(leaving.question().unwrap().choices()[0].label, "Abbrechen");
    leaving.heard(3, None);
    assert!(leaving.waiting());
    assert!(!leaving.take_close());
    leaving.cancel();
    leaving.heard(4, None);
    assert!(!leaving.take_close());
}

#[test]
fn delayed_locale_projection_cannot_replace_a_newer_action_reply_or_worker_notice() {
    let model = Cached;
    let (request, _requests) = mpsc::sync_channel(32);
    let replies = Arc::new(Shared::new(None));
    let mut app = App::from_view(
        Text::new().unwrap(),
        model.view(),
        model.unsaved(),
        Style::WINDOW,
        request,
        replies.clone(),
        Arc::new(AtomicBool::new(false)),
    );
    app.sequence = 2;
    app.busy = Some(2);
    let mut newer = model.view();
    newer.title = "New authoritative view".into();
    newer.rows[1].action_id = Some("new-save-action".into());
    newer.rows[1].enabled = false;
    replies.update(|slot| *slot = Some((2, newer.clone(), None)));
    app.poll();
    assert_eq!(app.acknowledged, 2);
    assert_eq!(app.busy, None);
    app.sequence = 3;
    app.busy = Some(3);
    app.presentation_replies
        .update(|slot| *slot = Some((1, model.view(), model.unsaved())));
    app.poll();
    assert_eq!(app.view, newer);
    assert_eq!(app.acknowledged, 2);
    assert_eq!(app.sequence, 3);
    assert_eq!(app.busy, Some(3));
    app.actor_failed = true;
    app.keep_worker_notice();
    let german = Preferences {
        language: Language::German,
        ..Default::default()
    };
    regional::with_preferences(&german, || {
        app.rebuild_presentation(model.view(), model.unsaved())
    });
    assert!(app
        .view
        .notice
        .as_ref()
        .unwrap()
        .starts_with("Die Einstellungsverarbeitung"));
    assert_eq!(app.acknowledged, 2);
    assert_eq!(app.busy, Some(3));
    app.worker_notice = false;
    app.view.notice = Some("external {name} reason".into());
    regional::with_preferences(&german, || {
        app.rebuild_presentation(model.view(), model.unsaved())
    });
    assert_eq!(app.view.notice.as_deref(), Some("external {name} reason"));
}
