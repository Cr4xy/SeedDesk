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

fn page(snapshot: Snapshot) -> (DefaultApplications<PreparedWorker>, PreparedWorker) {
    let worker = PreparedWorker::default();
    let mut model = Model::with_worker(worker.clone());
    model.refresh().unwrap();
    worker.complete(None, Ok(snapshot));
    assert!(model.poll());
    // A disconnected bell makes settle's outstanding-request path return
    // immediately. No assertion waits for wall time or a background worker.
    let (ring, woken) = mpsc::channel();
    drop(ring);
    (
        DefaultApplications {
            model: Some(model),
            stopped: None,
            woken,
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
