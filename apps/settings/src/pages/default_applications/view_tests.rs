use super::test_support::{override_choice, prepared_choice, prepared_snapshot};
use super::*;
use seeddesk_app_services::default_applications::{Snapshot, Update};
use seeddesk_control_ui::RowKind;
use seeddesk_settings_ui::test_support::form_helpers::{
    dropdown, edit, press as activate, require_row as row, FrozenView,
};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Queue {
    commands: Vec<Command>,
    updates: VecDeque<Update>,
}

// The form's Model contract is Send. Its prepared worker records admissions
// and returns only the completions the test supplies; it creates no thread.
#[derive(Clone, Default)]
struct PreparedWorker(Arc<Mutex<Queue>>);

impl Worker for PreparedWorker {
    fn submit(&mut self, command: Command) -> Result<u64, String> {
        let mut queue = self.0.lock().unwrap();
        queue.commands.push(command);
        Ok(queue.commands.len() as u64)
    }

    fn poll(&mut self) -> Option<Update> {
        self.0.lock().unwrap().updates.pop_front()
    }
}

impl PreparedWorker {
    fn complete(&self, saved: Option<Result<(), &str>>, snapshot: Result<Snapshot, &str>) {
        let mut queue = self.0.lock().unwrap();
        let request = queue.commands.len() as u64;
        queue.updates.push_back(Update {
            request,
            saved: saved.map(|result| result.map_err(str::to_owned)),
            snapshot: snapshot.map_err(str::to_owned),
        });
    }

    fn commands(&self) -> Vec<Command> {
        self.0.lock().unwrap().commands.clone()
    }
}

/// A bell nobody rings, for a page that is not being closed.
fn silent() -> Receiver<()> {
    mpsc::channel().1
}

fn page(snapshot: Snapshot) -> (DefaultApplications<PreparedWorker>, PreparedWorker) {
    let worker = PreparedWorker::default();
    let mut model = Model::with_worker(worker.clone());
    model.refresh().unwrap();
    worker.complete(None, Ok(snapshot));
    assert!(model.poll());
    (
        DefaultApplications {
            model: Some(model),
            stopped: None,
            woken: silent(),
            entered: true,
            refused: None,
        },
        worker,
    )
}

fn answers(view: &View, id: &str) -> Vec<String> {
    dropdown(view, id)
        .options
        .iter()
        .map(|option| option.id.clone())
        .collect()
}

fn chosen(view: &View, id: &str) -> Option<String> {
    let dropdown = dropdown(view, id);
    dropdown
        .chosen
        .map(|index| dropdown.options[index].label.clone())
}

/// The page offers its settings as dropdowns: no radio list is left on it.
fn no_choice_rows(view: &View) {
    assert!(
        !view
            .rows
            .iter()
            .any(|row| matches!(row.kind, RowKind::Choice(_))),
        "{:#?}",
        view.rows
    );
}

#[test]
fn each_common_setting_is_one_dropdown_that_saves_the_program_chosen_in_it() {
    let (mut page, worker) = page(prepared_snapshot());
    let view = page.view();
    no_choice_rows(&view);
    assert_eq!(
        answers(&view, "role:browser"),
        ["role:browser:alpha.desktop", "role:browser:beta.desktop"]
    );
    assert_eq!(chosen(&view, "role:browser").as_deref(), Some("alpha"));
    assert!(row(&view, "role:browser").enabled);
    assert!(answers(&view, "role:mail").is_empty());
    assert_eq!(
        dropdown(&view, "role:mail").shown(),
        ("No installed program can open these", false)
    );
    assert!(view.notice.is_none());

    activate(&mut page, "role:browser:beta.desktop");
    assert_eq!(
        worker.commands().last(),
        Some(&Command::Choose {
            selection: Selection::Browser,
            association_id: "beta.desktop".into(),
        })
    );
    let pending = page.view();
    assert_eq!(row(&pending, "status").label, "Saving your choice…");
    assert!(!row(&pending, "role:browser").enabled);
    assert_eq!(
        chosen(&pending, "role:browser").as_deref(),
        Some("alpha"),
        "what shows is the reading, not the intent"
    );

    let mut saved = prepared_snapshot();
    override_choice(&mut saved.browser, &["beta.desktop", "beta.desktop"]);
    worker.complete(Some(Ok(())), Ok(saved));
    page.refresh();
    let view = page.view();
    assert!(view.notice.is_none(), "success is the setting itself");
    assert!(!view.rows.iter().any(|row| row.id == "status"));
    assert_eq!(chosen(&view, "role:browser").as_deref(), Some("beta"));
    assert_eq!(
        answers(&view, "role:browser").last().map(String::as_str),
        Some("role-reset:browser"),
        "a setting of the person's own offers the system's choice back"
    );
    activate(&mut page, "role-reset:browser");
    assert_eq!(
        worker.commands().last(),
        Some(&Command::Reset {
            selection: Selection::Browser
        })
    );
}

/// A default recorded by an app's short name shows as that app, and choosing
/// it again is what records its full name.
#[test]
fn a_default_recorded_by_its_short_name_can_be_chosen_again() {
    let (current, _) = page(prepared_snapshot());
    assert!(!dropdown(&current.view(), "role:browser").repeats);

    let mut snapshot = prepared_snapshot();
    snapshot.browser.types[0].short_default = true;
    let (mut page, worker) = page(snapshot);
    let view = page.view();
    assert_eq!(chosen(&view, "role:browser").as_deref(), Some("alpha"));
    assert!(dropdown(&view, "role:browser").repeats);
    assert!(!dropdown(&view, TYPE_ROW).repeats);
    activate(&mut page, "role:browser:alpha.desktop");
    assert_eq!(
        worker.commands().last(),
        Some(&Command::Choose {
            selection: Selection::Browser,
            association_id: "alpha.desktop".into(),
        })
    );
}

#[test]
fn the_search_narrows_the_types_and_the_chosen_type_gets_a_dropdown_of_its_own() {
    let (mut page, worker) = page(prepared_snapshot());
    let view = page.view();
    assert_eq!(answers(&view, TYPE_ROW).len(), 3);
    assert_eq!(dropdown(&view, TYPE_ROW).shown(), ("Choose one", false));
    assert!(!view.rows.iter().any(|row| row.id == OPENS_ROW));

    edit(&mut page, SEARCH, "  HTTPS  ");
    let view = page.view();
    assert_eq!(answers(&view, TYPE_ROW), ["type:x-scheme-handler/https"]);
    assert_eq!(row(&view, SEARCH).kind, RowKind::Field("  HTTPS  ".into()));
    assert_eq!(worker.commands().len(), 1, "search is local");

    let exact = Selection::Type("x-scheme-handler/https".into());
    activate(&mut page, "type:x-scheme-handler/https");
    assert_eq!(
        worker.commands().last(),
        Some(&Command::Refresh {
            selection: Some(exact.clone())
        })
    );
    let mut snapshot = prepared_snapshot();
    let mut choice = prepared_choice(exact.clone(), &[None], &["alpha.desktop", "beta.desktop"]);
    for candidate in &mut choice.candidates {
        candidate.name = "Browser".into();
    }
    snapshot.inspected = Some(choice);
    worker.complete(None, Ok(snapshot));
    page.refresh();

    edit(&mut page, SEARCH, "html");
    let view = page.view();
    no_choice_rows(&view);
    assert_eq!(
        answers(&view, TYPE_ROW),
        ["type:x-scheme-handler/https", "type:text/html"],
        "the inspected type stays on offer whatever the search finds"
    );
    assert_eq!(
        chosen(&view, TYPE_ROW).as_deref(),
        Some("https: links (x-scheme-handler/https)")
    );
    let opens = dropdown(&view, OPENS_ROW);
    assert_eq!(
        opens
            .options
            .iter()
            .map(|option| option.label.as_str())
            .collect::<Vec<_>>(),
        ["Browser (alpha)", "Browser (beta)"],
        "two programs of the same name are told apart"
    );
    assert_eq!(opens.shown(), ("None chosen", false));

    activate(&mut page, "program:beta.desktop");
    assert_eq!(
        worker.commands().last(),
        Some(&Command::Choose {
            selection: exact,
            association_id: "beta.desktop".into(),
        })
    );
    assert!(!row(&page.view(), OPENS_ROW).enabled);
}

#[test]
fn what_is_wrong_with_a_setting_is_said_under_it() {
    let mut snapshot = prepared_snapshot();
    snapshot.browser.types[0].resolution.effective = Some("gone.desktop".into());
    snapshot.browser.types[0].default_status = Some(DefaultStatus::Missing);
    snapshot.browser.types[1].resolution.effective = Some("gone.desktop".into());
    snapshot.browser.types[1].default_status = Some(DefaultStatus::Missing);
    snapshot.file_manager.types[0].resolution.user_choice = Some(String::new());
    let (missing, _) = page(snapshot);
    let view = missing.view();
    assert_eq!(
        dropdown(&view, "role:browser").shown(),
        ("gone (not installed)", false)
    );
    assert!(row(&view, "note:browser")
        .label
        .contains("gone is set to open web links, but it is no longer installed"));
    assert!(row(&view, "note:file-manager")
        .label
        .contains("Your settings say no program opens folders"));
    assert!(!view.rows.iter().any(|row| row.id == "note:mail"));
    assert!(
        !answers(&view, "role:browser")
            .iter()
            .any(|answer| answer.starts_with(ROLE_RESET)),
        "inherited defaults have no setting of the person's own to reset"
    );

    let mut snapshot = prepared_snapshot();
    override_choice(&mut snapshot.browser, &["alpha.desktop", "beta.desktop"]);
    let (split, _) = page(snapshot);
    let view = split.view();
    assert_eq!(
        dropdown(&view, "role:browser").shown(),
        ("Different programs", false)
    );
    assert!(row(&view, "note:browser")
        .label
        .contains("Different programs open web links now"));
}

#[test]
fn a_save_that_did_not_hold_or_cannot_be_confirmed_is_told_and_stale_rows_wait_for_a_reading() {
    let (mut page, worker) = page(prepared_snapshot());
    activate(&mut page, "role:browser:beta.desktop");
    worker.complete(Some(Ok(())), Ok(prepared_snapshot()));
    page.refresh();
    let view = page.view();
    assert!(view
        .notice
        .as_deref()
        .unwrap()
        .contains("reading your settings back shows something else"));
    assert_eq!(chosen(&view, "role:browser").as_deref(), Some("alpha"));

    activate(&mut page, "role:browser:beta.desktop");
    worker.complete(Some(Ok(())), Err("readback unavailable"));
    page.refresh();
    let stale = page.view();
    let notice = stale.notice.as_deref().unwrap();
    assert!(notice.contains("cannot say whether your choice was saved"));
    assert!(notice.contains("readback unavailable"));
    assert_eq!(chosen(&stale, "role:browser").as_deref(), Some("alpha"));
    assert!(!row(&stale, "role:browser").enabled);
    assert!(row(&stale, REFRESH).enabled);
    let count = worker.commands().len();
    activate(&mut page, "role:browser:beta.desktop");
    assert_eq!(
        worker.commands().len(),
        count,
        "stale rows cannot submit a save"
    );
    assert!(page
        .view()
        .notice
        .unwrap()
        .contains("Read the settings again before changing them"));

    activate(&mut page, REFRESH);
    worker.complete(None, Ok(prepared_snapshot()));
    page.refresh();
    let fresh = page.view();
    assert!(fresh.notice.is_none());
    assert!(row(&fresh, "role:browser").enabled);
    assert!(!fresh.rows.iter().any(|row| row.id == REFRESH));
}

/// The page as Settings draws it, kept for a person to look at.
#[track_caller]
fn keep_painted(view: View, open: Option<&str>) {
    use seeddesk_app_drawing::text::Text;
    let mut app = seeddesk_control_ui::form::App::new(
        Text::new().unwrap(),
        TITLE,
        Box::new(FrozenView(view.clone())),
        Box::new(|| {}),
        crate::form::STYLE,
    );
    app.rebuild_presentation(view, None);
    app.resized(720, 760);
    if let Some(id) = open {
        assert!(app.open_dropdown_at(id));
    }
    let _ = crate::test_support::keep_rendered(app.width, app.height, 1, |canvas| {
        seeddesk_control_ui::paint::frame(canvas, &app);
    });
}

#[test]
fn the_page_as_settings_draws_it() {
    let (mut page, worker) = page(prepared_snapshot());
    keep_painted(page.view(), None);
    keep_painted(page.view(), Some("role:browser"));
    activate(&mut page, "type:text/html");
    let mut snapshot = prepared_snapshot();
    snapshot.inspected = Some(prepared_choice(
        Selection::Type("text/html".into()),
        &[Some("beta.desktop")],
        &["alpha.desktop", "beta.desktop"],
    ));
    worker.complete(None, Ok(snapshot));
    page.refresh();
    keep_painted(page.view(), Some(OPENS_ROW));
}

#[test]
fn slow_settings_hold_up_neither_the_status_nor_the_search_and_an_idle_page_asks_for_nothing() {
    let (mut page, worker) = page(prepared_snapshot());
    assert_eq!(page.refresh_within(), None, "nothing is on its way");

    // The worker has not answered, and the press is over all the same.
    activate(&mut page, "role:browser:beta.desktop");
    let pending = page.view();
    assert_eq!(row(&pending, "status").label, "Saving your choice…");
    assert_eq!(page.refresh_within(), Some(ANSWER_LOOK));
    page.refresh();
    assert_eq!(row(&page.view(), "status").label, "Saving your choice…");

    // Typing narrows the list while the save is still running.
    edit(&mut page, SEARCH, "html");
    assert_eq!(answers(&page.view(), TYPE_ROW), ["type:text/html"]);
    assert_eq!(worker.commands().len(), 2, "search is local");

    let mut saved = prepared_snapshot();
    override_choice(&mut saved.browser, &["beta.desktop", "beta.desktop"]);
    worker.complete(Some(Ok(())), Ok(saved));
    page.refresh();
    let view = page.view();
    assert_eq!(chosen(&view, "role:browser").as_deref(), Some("beta"));
    assert_eq!(answers(&view, TYPE_ROW), ["type:text/html"]);
    assert_eq!(page.refresh_within(), None);
}

#[test]
fn closing_settings_lets_a_choice_still_being_saved_finish() {
    let (mut page, worker) = page(prepared_snapshot());
    let (ring, woken) = mpsc::channel();
    page.woken = woken;
    assert_eq!(page.unsaved(), None);
    activate(&mut page, REFRESH);
    assert_eq!(page.unsaved(), None, "a reading is nothing to lose");
    worker.complete(None, Ok(prepared_snapshot()));
    page.refresh();

    activate(&mut page, "role:browser:beta.desktop");
    let unsaved = page.unsaved().expect("the choice is not saved yet");
    assert_eq!(unsaved.what, "the default applications");
    loc::in_language(seeddesk_locale::Language::German, || {
        assert_eq!(page.unsaved().unwrap().what, "den Standardanwendungen");
    });
    let mut saved = prepared_snapshot();
    override_choice(&mut saved.browser, &["beta.desktop", "beta.desktop"]);
    worker.complete(Some(Ok(())), Ok(saved));
    ring.send(()).unwrap();
    activate(&mut page, &unsaved.save);
    assert_eq!(page.unsaved(), None);
    assert_eq!(
        chosen(&page.view(), "role:browser").as_deref(),
        Some("beta")
    );

    // A worker that is gone holds the window up no longer, and the page still says so.
    activate(&mut page, "role-reset:browser");
    drop(ring);
    activate(&mut page, FINISH_SAVING);
    assert!(page.unsaved().is_some());
}

#[test]
fn the_first_reading_shows_the_settings_in_their_places_and_a_failed_one_offers_another() {
    let worker = PreparedWorker::default();
    let mut page = DefaultApplications {
        model: Some(Model::with_worker(worker.clone())),
        stopped: None,
        woken: silent(),
        entered: false,
        refused: None,
    };
    let named = |view: &View| -> Vec<String> {
        view.rows
            .iter()
            .filter(|row| row.kind.is_heading() || row.kind.control())
            .map(|row| row.id.clone())
            .collect()
    };
    let before = page.view();
    page.refresh();
    assert_eq!(page.refresh_within(), Some(ANSWER_LOOK));
    let reading = page.view();
    assert_eq!(named(&before), named(&reading));
    assert_eq!(
        dropdown(&reading, "role:browser").shown(),
        ("Reading…", false)
    );
    assert!(!row(&reading, "role:browser").enabled);
    assert_eq!(
        row(&reading, "status").label,
        "Reading which programs open what…"
    );
    // A press or a word typed meanwhile is taken without waiting.
    edit(&mut page, SEARCH, "html");
    assert_eq!(
        row(&page.view(), SEARCH).kind,
        RowKind::Field("html".into())
    );

    worker.complete(None, Ok(prepared_snapshot()));
    page.refresh();
    let read = page.view();
    assert_eq!(named(&read), named(&reading), "nothing moves");
    assert_eq!(answers(&read, TYPE_ROW), ["type:text/html"]);

    let worker = PreparedWorker::default();
    let mut page = DefaultApplications {
        model: Some(Model::with_worker(worker.clone())),
        stopped: None,
        woken: silent(),
        entered: false,
        refused: None,
    };
    page.refresh();
    worker.complete(None, Err("catalog unavailable"));
    page.refresh();
    let failed = page.view();
    assert_eq!(named(&failed), [REFRESH]);
    assert_eq!(
        failed.notice.as_deref(),
        Some("The default applications could not be read. catalog unavailable")
    );
}

/// No row says anything the catalog translates in English.
#[track_caller]
fn nothing_in_english(view: &View) {
    let mut words: Vec<&str> = vec![&view.title];
    for row in &view.rows {
        words.push(&row.label);
        if let RowKind::Dropdown(dropdown) = &row.kind {
            words.push(dropdown.shown().0);
            words.extend(dropdown.options.iter().map(|option| option.label.as_str()));
        }
    }
    for word in words {
        assert_eq!(
            loc::CATALOG.text_or_key(seeddesk_locale::Language::German, word),
            word,
            "shown in English"
        );
    }
}

#[test]
fn the_german_page_shows_its_settings_notes_and_refusals_in_german() {
    use seeddesk_locale::Language;
    loc::in_language(Language::German, || {
        let mut snapshot = prepared_snapshot();
        override_choice(&mut snapshot.browser, &["alpha.desktop", "beta.desktop"]);
        snapshot.mailer.types[0].resolution.effective = Some("gone.desktop".into());
        snapshot.mailer.types[0].default_status = Some(DefaultStatus::Missing);
        snapshot.file_manager.types[0].resolution.user_choice = Some(String::new());
        let (mut page, worker) = page(snapshot);
        let view = page.view();
        nothing_in_english(&view);
        assert_eq!(view.title, "Standardanwendungen");
        assert_eq!(row(&view, "role:browser").label, "Webbrowser");
        assert_eq!(
            dropdown(&view, "role:browser").shown(),
            ("Verschiedene Programme", false)
        );
        assert_eq!(
            dropdown(&view, "role:browser")
                .options
                .last()
                .unwrap()
                .label,
            "Auswahl des Systems verwenden"
        );
        assert_eq!(
            row(&view, "note:browser").label,
            "Derzeit öffnen verschiedene Programme Weblinks. Wenn Sie hier eines auswählen, öffnet es alle."
        );
        assert_eq!(
            row(&view, "note:mail").label,
            "gone soll E-Mail-Adressen öffnen, ist aber nicht mehr installiert. Wählen Sie ein anderes Programm."
        );
        assert_eq!(
            row(&view, "note:file-manager").label,
            "Nach Ihren Einstellungen öffnet kein Programm Ordner. Wählen Sie eines dafür aus."
        );
        assert_eq!(
            dropdown(&view, "role:mail").shown(),
            ("Kein installiertes Programm kann dies öffnen", false)
        );
        assert_eq!(
            dropdown(&view, TYPE_ROW).shown(),
            ("Bitte auswählen", false)
        );
        assert_eq!(
            row(&view, "types-omitted").label,
            "Dieser Computer kennt 3 Typen mehr, als diese Liste fasst."
        );
        keep_painted(view, None);

        edit(&mut page, SEARCH, "zip");
        assert_eq!(
            dropdown(&page.view(), TYPE_ROW).shown(),
            ("Keine Treffer für „zip“", false)
        );
        activate(&mut page, "role:browser:beta.desktop");
        assert_eq!(
            row(&page.view(), "status").label,
            "Ihre Auswahl wird gespeichert …"
        );
        // A reason of SeedDesk's own is translated, any other stays as it came.
        for (reason, said) in [
            (
                "The application list could not be requested.",
                "Die Anwendungsliste konnte nicht angefordert werden.",
            ),
            ("opaque {reason} ä", "opaque {reason} ä"),
        ] {
            worker.complete(Some(Err(reason)), Ok(prepared_snapshot()));
            page.refresh();
            assert_eq!(
                page.view().notice.unwrap(),
                format!("Ihre Auswahl konnte nicht gespeichert werden. Die Seite zeigt, was jetzt in Ihren Einstellungen steht. {said}")
            );
            activate(&mut page, "role:browser:beta.desktop");
        }
        activate(&mut page, "role:browser:alpha.desktop");
        let refused = page.view().notice.unwrap();
        assert!(refused.starts_with("Die letzte Änderung läuft noch."));
    });
    for (count, said) in [
        (
            1,
            "1 more matches. Type more of the name to narrow the list.",
        ),
        (2, "2 more match. Type more of the name to narrow the list."),
    ] {
        assert_eq!(
            loc::plural(
                "default.types.more",
                count,
                &[("count", &count.to_string())]
            ),
            said
        );
    }
}
