use super::*;
use crate::pages::account::{
    model::{Effect, Reply, Request},
    password::{self, Prompt},
    view,
};
use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_toolkit::user_profile::{Error, Profile, Snapshot};

fn snapshot(name: &str) -> Snapshot {
    Snapshot {
        profile: Profile {
            uid: 1001,
            username: "person".into(),
            real_name: name.into(),
            icon_file: "fixture.png".into(),
        },
        thumbnail: Some(Arc::new(Image {
            width: 2,
            height: 2,
            pixels: [24, 120, 200, 255].repeat(4),
        })),
        picture_error: None,
    }
}
fn state() -> State {
    let mut state = State::new(1001);
    state.observe(Ok(snapshot("Original Name")));
    state
}
fn window(state: State) -> App {
    let mut app = App::new(Text::new().unwrap(), Controller::with_state(state));
    app.resized(760, 740);
    app
}
fn password_app() -> App {
    let mut state = state();
    state.act(Action::PasswordStart);
    let dialog = state.password.as_ref().unwrap().id;
    state.password_update(dialog, question(1));
    window(state)
}
fn question(id: u64) -> password::View {
    password::View {
        prompt: Some(Prompt {
            id,
            text: "Current password: ".into(),
        }),
        ..Default::default()
    }
}
fn paint(app: &App) {
    let mut pixels = vec![0; app.width as usize * app.height as usize * 4];
    view::frame(&mut Canvas::new(&mut pixels, app.width, app.height, 1), app);
    seeddesk_app_media::frame_png::keep(&pixels, app.width, app.height, 1);
    assert!(pixels.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0));
}
fn press(app: &mut App, target: Target) {
    let (x, y) = view::layout(app).area(target).unwrap().middle();
    assert_eq!(app.target_at(x, y), Some(target));
    app.pointer_moved(x, y);
    assert!(app.press(x, y));
    assert!(app.release(x, y));
}
fn service_request(app: &mut App) -> (u64, Request) {
    let mut effects = app.controller.take_test_effects();
    assert_eq!(effects.len(), 1);
    let Effect::Service { id, request } = effects.pop().unwrap() else {
        panic!("service request expected")
    };
    (id, request)
}

#[test]
fn dialog_buttons_take_pointer_input_and_cancel_wipes_the_response() {
    let mut app = password_app();
    assert_eq!(app.focus, Some(Target::Response));
    app.response.insert("artificial-secret");
    let inventory = view::inventory(&app, 512);
    let response = inventory
        .nodes
        .iter()
        .find(|node| node.control_id.as_deref() == Some("account-password-response"))
        .unwrap();
    assert!(response.value.is_none());
    assert!(!serde_json::to_string(&inventory)
        .unwrap()
        .contains("artificial-secret"));
    let behind = view::layout(&app).name_field().middle();
    assert_ne!(app.target_at(behind.0, behind.1), Some(Target::Name));
    paint(&app);
    press(&mut app, Target::Cancel);
    assert!(app.response.is_empty());
    assert!(app.state().password.is_none());
    assert_eq!(
        app.state().password_outcome,
        Some(Outcome::Failed(password::Error::Cancelled))
    );
}

#[test]
fn refused_response_remains_retryable_and_admitted_questions_do_not_reopen() {
    let mut app = password_app();
    let (dialog, prompt) = app.question().unwrap();
    app.response.insert("artificial-secret");
    press(&mut app, Target::Continue);
    // The fixture has no passwd session, so production dispatch refuses the
    // enqueue. A click must never disable this unanswered question forever.
    assert!(app.response.is_empty());
    assert_eq!(app.question(), Some((dialog, prompt)));
    assert!(app.enabled(Target::Response));
    assert!(app.enabled(Target::Continue));
    assert!(app.complaint.is_some());
    assert_eq!(app.state().work.unwrap().status, WorkStatus::NeedsInput);
    app.controller
        .test_state()
        .password_response_enqueued(dialog, prompt, Ok(()));
    app.sync();
    assert!(app.question().is_none());
    assert!(!app.enabled(Target::Continue));
    app.controller
        .test_state()
        .password_update(dialog, question(prompt));
    app.sync();
    assert!(app.question().is_none());
    app.controller
        .test_state()
        .password_update(dialog, question(prompt + 1));
    app.sync();
    assert_eq!(app.question(), Some((dialog, prompt + 1)));
    assert_eq!(app.focus, Some(Target::Response));
    assert!(app.response.is_empty());
}

#[test]
fn oversized_responses_are_wiped_and_refused_without_submitting_a_prefix() {
    for typed in ["x".repeat(600), "界".repeat(180)] {
        let mut app = password_app();
        let question = app.question();
        app.response.insert(&typed);
        assert!(app.response.text().len() > 510);
        assert!(app.activate(Target::Continue));
        assert!(app.response.is_empty());
        assert_eq!(app.question(), question);
        assert_eq!(
            app.complaint,
            Some(deferred(password::Error::InvalidResponse.message(), &[]))
        );
        assert_eq!(app.state().work.unwrap().status, WorkStatus::NeedsInput);
        assert!(
            app.state().error.is_none(),
            "no session enqueue was attempted"
        );
    }
}

#[test]
fn tab_enter_escape_and_terminal_close_follow_the_actual_dialog_state() {
    let mut app = password_app();
    app.response.insert("artificial-secret");
    assert!(app.key(Key::Tab, TextFieldModifiers::default()));
    assert_eq!(app.focus, Some(Target::Continue));
    assert!(app.key(Key::Enter, TextFieldModifiers::default()));
    assert!(app.response.is_empty());
    let dialog = app.state().password.as_ref().unwrap().id;
    app.controller.test_state().password_update(
        dialog,
        password::View {
            outcome: Some(Outcome::Changed),
            ..Default::default()
        },
    );
    app.sync();
    assert_eq!(view::label(&app, Target::Cancel), "Close");
    assert!(app.dialog_finished());
    assert_eq!(app.state().work.unwrap().status, WorkStatus::Succeeded);
    paint(&app);
    press(&mut app, Target::Cancel);
    assert!(app.state().password.is_none());
    assert_eq!(app.state().password_outcome, Some(Outcome::Changed));
    assert!(app.password_result().unwrap().0.contains("changed"));

    let mut app = password_app();
    app.response.insert("another-artificial-secret");
    assert!(app.key(Key::Escape, TextFieldModifiers::default()));
    assert!(app.response.is_empty());
    assert!(app.state().password.is_none());
}

#[test]
fn close_save_sends_both_drafts_in_order_and_preserves_a_denied_name() {
    for deny_name in [false, true] {
        let mut state = state();
        state.act(Action::EditName("Edited Name".into()));
        state.act(Action::ResetPicture);
        let mut app = window(state);
        paint(&app);
        app.save_before_close();
        let (name_id, request) = service_request(&mut app);
        assert!(matches!(request, Request::SetName { ref name, .. } if name == "Edited Name"));
        assert!(app.saving());
        let name = if deny_name {
            "Original Name"
        } else {
            "Edited Name"
        };
        app.controller.test_state().complete(
            name_id,
            if deny_name {
                Err(Error::Denied)
            } else {
                Ok(Reply::Profile(snapshot(name)))
            },
        );
        app.sync();
        let (picture_id, request) = service_request(&mut app);
        assert!(matches!(
            request,
            Request::SetPicture {
                picture: PictureDraft::Reset,
                ..
            }
        ));
        let mut saved = snapshot(name);
        saved.thumbnail = None;
        saved.profile.icon_file.clear();
        app.controller
            .test_state()
            .complete(picture_id, Ok(Reply::Profile(saved)));
        app.sync();
        assert!(!app.saving());
        assert_eq!(app.state().name_unsaved(), deny_name);
        assert!(!app.state().picture_unsaved());
        assert_eq!(app.name.text(), "Edited Name");
        assert!(app.controller.take_test_effects().is_empty());
    }
}

#[test]
fn small_page_scrolls_to_fields_and_its_scrollbar_moves_the_content() {
    let mut app = window(state());
    app.resized(480, 360);
    // Reveal reports whether scrolling changed. Start with the field above
    // the viewport rather than assuming this font needs an initial scroll.
    let extent = app.extent();
    app.scroll.set(usize::MAX, extent);
    assert!(view::layout(&app).name_field().y < 0);
    app.focus = Some(Target::Name);
    assert!(app.reveal_focus());
    let layout = view::layout(&app);
    assert!(layout.name_field().y >= 0);
    assert!(layout.name_field().bottom() <= app.height);
    paint(&app);
    let bar = app.scroll.bar(layout.scrollbar_track, app.extent());
    assert!(!bar.thumb.is_empty());
    let (x, y) = bar.thumb.middle();
    let before = app.scroll.within(app.extent());
    assert!(app.press(x, y));
    app.pointer_moved(x, y + 80.0);
    assert!(app.scroll.within(app.extent()) > before);
    assert!(app.release(x, y + 80.0));
    assert!(!app.scroll.held());
}

#[test]
fn saved_picture_pixels_are_shared_and_errors_remain_dismissible() {
    let mut app = window(state());
    let picture = app.shown_picture().unwrap();
    assert_eq!(picture.pixels()[0], 0xff1878c8);
    app.sync();
    assert!(Arc::ptr_eq(&picture, &app.shown_picture().unwrap()));
    app.controller.test_state().error = Some("System authorization was denied.".into());
    app.sync();
    paint(&app);
    assert_eq!(app.status_action(), Some("Dismiss"));
    app.activate(Target::Status);
    assert!(app.state().error.is_none());

    let mut state = State::new(1001);
    state.observe(Err(Error::Unavailable));
    let mut unavailable = window(state);
    assert_eq!(unavailable.status_action(), Some("Read again"));
    assert!(!unavailable.enabled(Target::Name));
    unavailable.activate(Target::Status);
    assert!(matches!(
        service_request(&mut unavailable).1,
        Request::Refresh
    ));
}

#[test]
fn settings_inventory_owns_one_fresh_scope_and_never_publishes_secrets() {
    use seeddesk_app_widgets::field_input::{Clipboard, Input};
    let mut fixture = password_app();
    let (dialog, prompt) = fixture.question().unwrap();
    fixture.response.insert("artificial-secret");
    let mut fixture = Some(fixture);
    let mut shell = crate::shell::Shell::new(Text::new().unwrap());
    shell.resized(1200, 900);
    let mut input = Input::new(Clipboard::default());
    shell.select(crate::page::PageId::Account, &mut input, &mut |_| {
        Box::new(AccountPage::from_app(fixture.take().unwrap()))
    });
    let answer = crate::shell::inspect::inventory(&mut shell, 512).unwrap();
    assert_eq!(answer["nodes_complete"], true);
    let nodes = answer["nodes"].as_array().unwrap();
    let scopes: Vec<_> = nodes
        .iter()
        .filter(|node| node["value"]["kind"] == "scope")
        .collect();
    assert_eq!(scopes.len(), 1);
    assert_eq!(scopes[0]["control_id"], "settings-window");
    assert_eq!(scopes[0]["role"], "window");
    assert!(scopes[0]["parent"].is_null());
    assert_eq!(scopes[0]["value"]["modal"]["identity"], "account-password");
    assert_eq!(scopes[0]["value"]["work"]["identity"], dialog.to_string());
    assert_eq!(scopes[0]["value"]["work"]["state"], "needs_input");
    let submit = nodes
        .iter()
        .find(|node| node["control_id"] == "account-password-submit")
        .unwrap();
    assert_eq!(submit["value"]["namespace"], "account.password.prompt");
    assert_eq!(submit["value"]["identity"], prompt.to_string());
    assert_eq!(submit["value"]["incarnation"], dialog.to_string());
    let response = nodes
        .iter()
        .find(|node| node["control_id"] == "account-password-response")
        .unwrap();
    assert!(response.get("value").is_none());
    assert!(!answer.to_string().contains("artificial-secret"));
}

#[test]
fn the_magnifier_follows_the_box_with_the_keys_into_sight_and_into_the_dialog() {
    use crate::page::Page as _;
    let mut app = window(state());
    app.resized(480, 360);
    let extent = app.extent();
    app.scroll.set(usize::MAX, extent);
    app.focus = Some(Target::Name);
    let mut page = AccountPage::from_app(app);
    let hidden = page.focus_geometry().expect("the name box has the keys");
    assert!(hidden.offscreen && hidden.rectangle.is_none(), "{hidden:?}");
    assert!(page.0.reveal_focus());
    let shown = page.focus_geometry().unwrap();
    assert!(shown.valid(), "{shown:?}");
    assert_eq!(shown.target, "Name");
    let area = shown.rectangle.expect("the name box is in sight");
    let name = view::layout(&page.0).name_field();
    assert_eq!(
        (area.x, area.y, area.width, area.height),
        (name.x, name.y, name.width, name.height)
    );

    let page = AccountPage::from_app(password_app());
    let answer = page
        .focus_geometry()
        .expect("the dialog's box has the keys");
    assert_eq!(answer.target, "Response");
    let area = answer.rectangle.expect("the dialog is shown");
    let field = view::layout(&page.0).area(Target::Response).unwrap();
    assert_eq!(
        (area.x, area.y, area.width, area.height),
        (field.x, field.y, field.width, field.height)
    );
}

const NAME_REFUSED: &str = "Use a full name without control characters, colons or commas.";

fn named(app: &App, id: &str) -> Option<String> {
    view::inventory(app, 512)
        .nodes
        .into_iter()
        .find(|node| node.control_id.as_deref() == Some(id))
        .map(|node| node.label)
}

#[test]
fn a_name_the_account_refuses_is_explained_as_it_is_typed_and_on_enter() {
    use seeddesk_app_widgets::field_input::Host as _;
    let mut app = window(state());
    app.focus = Some(Target::Name);
    for refused in [",", ":"] {
        app.name.insert(refused);
        app.text_field_changed();
        assert_eq!(
            named(&app, "account-name-error").as_deref(),
            Some(NAME_REFUSED)
        );
        assert!(!app.enabled(Target::SaveName));
        app.key(Key::Enter, TextFieldModifiers::default());
        assert!(app.controller.take_test_effects().is_empty());
        // Reading the account again leaves both the draft and the reason.
        app.controller
            .test_state()
            .observe(Ok(snapshot("Original Name")));
        app.sync();
        assert!(named(&app, "account-name-error").is_some());
        paint(&app);
        app.activate(Target::DiscardName);
        assert_eq!(named(&app, "account-name-error"), None);
    }
    app.name.insert(" Junior");
    app.text_field_changed();
    assert_eq!(named(&app, "account-name-error"), None);
    assert!(app.enabled(Target::SaveName));
}

#[test]
fn closing_with_a_refused_name_saves_the_rest_and_shows_why() {
    let mut state = state();
    state.act(Action::EditName("Surname, First".into()));
    state.act(Action::ResetPicture);
    let mut app = window(state);
    app.resized(480, 360);
    app.save_before_close();
    let (id, request) = service_request(&mut app);
    assert!(matches!(request, Request::SetPicture { .. }));
    let mut saved = snapshot("Original Name");
    saved.thumbnail = None;
    app.controller
        .test_state()
        .complete(id, Ok(Reply::Profile(saved)));
    app.sync();
    assert!(!app.saving());
    assert!(app.state().name_unsaved());
    let extent = app.extent();
    app.scroll.set(usize::MAX, extent);
    assert!(app.reveal_unsaved());
    assert_eq!(app.focus, Some(Target::Name));
    let layout = view::layout(&app);
    let reason = layout.name_error.expect("the reason is on the page");
    assert!(layout.name_field().y >= 0 && reason.bottom() <= app.height);
}

#[test]
fn a_close_save_waits_for_a_read_under_way_instead_of_dropping_the_drafts() {
    let mut state = state();
    state.act(Action::EditName("Edited Name".into()));
    let mut app = window(state);
    app.dispatch(Action::Refresh);
    let (id, _) = service_request(&mut app);
    app.save_before_close();
    assert!(app.saving());
    assert!(app.controller.take_test_effects().is_empty());
    app.controller
        .test_state()
        .complete(id, Ok(Reply::Profile(snapshot("Original Name"))));
    app.sync();
    let (_, request) = service_request(&mut app);
    assert!(matches!(request, Request::SetName { ref name, .. } if name == "Edited Name"));
}

#[test]
fn a_long_password_question_wraps_above_the_box_at_every_window_size() {
    let asked = "Your password has expired. ".repeat(6) + "Choose a new password: ";
    for (width, height) in [(760, 740), (480, 360)] {
        let mut state = state();
        state.act(Action::PasswordStart);
        let dialog = state.password.as_ref().unwrap().id;
        let mut view = question(1);
        view.prompt.as_mut().unwrap().text = asked.clone();
        state.password_update(dialog, view);
        let mut app = window(state);
        app.resized(width, height);
        paint(&app);
        let rows = view::prompt_rows(&app);
        assert!(rows.len() > 1, "{rows:?}");
        for (area, words) in &rows {
            assert!(app.text.measure(words, view::body_size()) <= area.width);
        }
        assert!(rows.last().unwrap().1.contains("password:"));
        let field = view::layout(&app).area(Target::Response).unwrap();
        assert!(rows.last().unwrap().0.bottom() <= field.y);
        let cancel = view::layout(&app).area(Target::Cancel).unwrap();
        assert!(field.bottom() <= cancel.y && cancel.bottom() <= height);
        let described = named(&app, "account-password-prompt").unwrap();
        assert!(described.starts_with("Your password has expired."));
    }
}

/// Every label the window publishes, with paragraphs joined back from their lines.
fn said(app: &App) -> String {
    let labels: Vec<_> = view::inventory(app, 512)
        .nodes
        .into_iter()
        .map(|node| node.label)
        .collect();
    labels.join(" ")
}

/// No label of the page is still the English wording of something the catalog translates.
#[track_caller]
fn nothing_in_english(app: &App) {
    for node in view::inventory(app, 512).nodes {
        assert_eq!(
            loc::CATALOG.text_or_key(seeddesk_locale::Language::German, &node.label),
            node.label,
            "shown in English"
        );
    }
}

#[test]
fn the_german_page_and_its_password_dialog_show_no_english_of_their_own() {
    use seeddesk_locale::Language;
    loc::in_language(Language::German, || {
        let mut app = window(state());
        app.resized(760, 1400);
        nothing_in_english(&app);
        let page = said(&app);
        for words in [
            "Benutzerkonto",
            "Kontobild",
            "Angemeldet als person",
            "Bild auswählen …",
            "Bild entfernen",
            "Vollständiger Name",
            "Namen speichern",
            "Namen verwerfen",
            "Ihr Anmeldename bleibt person.",
            "Passwort ändern …",
            "In Schlüsselbunden liegen gespeicherte Passwörter",
        ] {
            assert!(page.contains(words), "{words} missing: {page}");
        }
        paint(&app);

        // A name the account refuses, and a page that says what it is unsaved about.
        app.dispatch(Action::EditName("Jemand, anders".into()));
        assert!(said(&app).contains("ohne Steuerzeichen, Doppelpunkte oder Kommas"));
        let page = AccountPage::from_app(app);
        assert_eq!(page.preclose(), Preclose::Unsaved("Ihren Kontodaten"));

        let mut app = password_app();
        nothing_in_english(&app);
        let dialog = said(&app);
        for words in [
            "Passwort ändern",
            "Beantworten Sie jede Frage",
            "Current password:",
            "Antwort",
            "Weiter",
            "Abbrechen",
        ] {
            assert!(dialog.contains(words), "{words} missing: {dialog}");
        }
        paint(&app);
        // A program that asks without any words still gets a question of ours.
        let id = app.state().password.as_ref().unwrap().id;
        app.controller.test_state().password_update(
            id,
            password::View {
                prompt: Some(Prompt {
                    id: 2,
                    text: String::new(),
                }),
                ..Default::default()
            },
        );
        app.sync();
        assert_eq!(
            app.prompt_text(),
            Some("Antwort an das Passwortprogramm des Systems")
        );
        app.response.insert("artificial-secret");
        press(&mut app, Target::Continue);
        assert!(said(&app).contains("Die Passwortfrage hat sich geändert."));
        press(&mut app, Target::Cancel);
        assert_eq!(
            app.password_result(),
            Some((
                "Die Passwortänderung wurde abgebrochen. Eine Änderung des Passworts wurde nicht bestätigt.".into(),
                true
            ))
        );
    });
}

#[test]
fn account_errors_follow_the_language_and_a_foreign_reason_stays_as_it_came() {
    use seeddesk_locale::Language;
    let own = [
        (Error::Unavailable, "Der Kontodienst ist nicht verfügbar."),
        (
            Error::Denied,
            "Das System hat diese Kontoänderung nicht genehmigt.",
        ),
        (Error::Cancelled, "Die Kontoänderung wurde abgebrochen."),
        (
            Error::Uncertain,
            "Der Kontodienst hat das Ergebnis nicht bestätigt.",
        ),
        (
            Error::Invalid("Your account picture could not be prepared.".into()),
            "Ihr Kontobild konnte nicht vorbereitet werden.",
        ),
    ];
    for (error, german) in own {
        let app = loc::in_language(Language::English, || {
            let mut state = state();
            state.observe(Err(error.clone()));
            window(state)
        });
        loc::in_language(Language::English, || {
            assert_eq!(app.status(), Some((error.to_string(), true)));
            assert_eq!(app.status_action(), Some("Dismiss"));
        });
        loc::in_language(Language::German, || {
            let (said, failed) = app.status().unwrap();
            assert!(failed && said.starts_with(german), "{said}");
            assert_eq!(app.status_action(), Some("Ausblenden"));
        });
    }
    let mut state = state();
    state.observe(Err(Error::Invalid("opaque {reason} ä".into())));
    let app = window(state);
    loc::in_language(Language::German, || {
        assert_eq!(app.status(), Some(("opaque {reason} ä".into(), true)));
    });
    // Every reason the account client itself words is known to the page.
    for error in [
        seeddesk_app_toolkit::user_profile::SubmittedIcon::create(b"no picture")
            .err()
            .unwrap(),
        crate::pages::account::service::prepare_picture(std::path::Path::new("/nowhere"))
            .unwrap_err(),
    ] {
        let mut state = State::new(1001);
        state.observe(Err(error.clone()));
        let app = window(state);
        loc::in_language(Language::German, || {
            assert_ne!(app.status().unwrap().0, error.to_string());
        });
    }
}
