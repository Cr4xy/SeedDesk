use super::super::test_support::{override_choice, prepared_choice, prepared_snapshot};
use super::*;
use seeddesk_app_services::associations::Scope;
use seeddesk_app_services::default_applications::DefaultStatus;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

#[derive(Default)]
struct Queue {
    commands: Vec<Command>,
    updates: VecDeque<Update>,
    reject: Option<String>,
}

#[derive(Clone, Default)]
struct PreparedWorker(Rc<RefCell<Queue>>);

impl Worker for PreparedWorker {
    fn submit(&mut self, command: Command) -> Result<u64, String> {
        let mut queue = self.0.borrow_mut();
        if let Some(reason) = queue.reject.take() {
            return Err(reason);
        }
        queue.commands.push(command);
        Ok(queue.commands.len() as u64)
    }

    fn poll(&mut self) -> Option<Update> {
        self.0.borrow_mut().updates.pop_front()
    }
}

impl PreparedWorker {
    fn complete(
        &self,
        request: u64,
        saved: Option<Result<(), &str>>,
        snapshot: Result<Snapshot, &str>,
    ) {
        self.0.borrow_mut().updates.push_back(Update {
            request,
            saved: saved.map(|result| result.map_err(str::to_owned)),
            snapshot: snapshot.map_err(str::to_owned),
        });
    }
}

fn can_reset(model: &Model<PreparedWorker>, selection: &Selection) -> bool {
    model.can_change(selection)
        && model
            .choice(selection)
            .is_some_and(|choice| choice.can_reset)
}

fn loaded() -> (Model<PreparedWorker>, PreparedWorker) {
    let worker = PreparedWorker::default();
    let mut model = Model::with_worker(worker.clone());
    let request = model.refresh().unwrap();
    worker.complete(request, None, Ok(prepared_snapshot()));
    assert!(model.poll());
    (model, worker)
}

#[test]
fn an_exact_scheme_remains_separate_from_the_grouped_browser() {
    let (mut model, worker) = loaded();
    model.set_search("  HTTPS  ".into());
    assert_eq!(
        model.visible_types().collect::<Vec<_>>(),
        ["x-scheme-handler/https"]
    );
    assert_eq!(model.omitted_types(), 3);
    let exact = Selection::Type("x-scheme-handler/https".into());
    let request = model
        .select_type("X-SCHEME-HANDLER/HTTPS")
        .unwrap()
        .unwrap();
    assert_eq!(model.kind(), Some("x-scheme-handler/https"));
    assert_eq!(
        worker.0.borrow().commands.last(),
        Some(&Command::Refresh {
            selection: Some(exact.clone())
        })
    );
    assert!(model.type_choice().is_none());
    let mut snapshot = prepared_snapshot();
    snapshot.inspected = Some(prepared_choice(exact.clone(), &[None], &["beta.desktop"]));
    worker.complete(request, None, Ok(snapshot));
    model.poll();
    assert!(model.can_change(&exact));
    assert_eq!(model.select_type("x-scheme-handler/https"), Ok(None));
    model.choose(exact.clone(), "beta.desktop").unwrap();
    assert_eq!(
        worker.0.borrow().commands.last(),
        Some(&Command::Choose {
            selection: exact,
            association_id: "beta.desktop".into()
        })
    );
    assert_eq!(
        model.snapshot().unwrap().browser.common_default(),
        Some("alpha.desktop")
    );
}

#[test]
fn a_change_to_a_common_setting_reads_the_inspected_type_again_and_keeps_its_save() {
    let (mut model, worker) = loaded();
    let exact = Selection::Type("text/html".into());
    let request = model.select_type("text/html").unwrap().unwrap();
    let mut inspected = prepared_snapshot();
    inspected.inspected = Some(prepared_choice(
        exact.clone(),
        &[Some("alpha.desktop")],
        &["alpha.desktop"],
    ));
    worker.complete(request, None, Ok(inspected));
    model.poll();
    assert!(model.type_choice().is_some());

    let request = model.choose(Selection::Browser, "beta.desktop").unwrap();
    let mut saved = prepared_snapshot();
    override_choice(&mut saved.browser, &["beta.desktop", "beta.desktop"]);
    // The backend answers a change with the setting it changed inspected.
    saved.inspected = Some(saved.browser.clone());
    worker.complete(request, Some(Ok(())), Ok(saved.clone()));
    assert!(model.poll());
    assert_eq!(model.completion().unwrap().save, SaveState::Confirmed);
    let follow_up = model.pending().expect("the inspected type is read again");
    assert!(follow_up.follow_up);
    assert_eq!(
        follow_up.command,
        Command::Refresh {
            selection: Some(exact.clone())
        }
    );
    assert!(
        !model.can_change(&Selection::Browser),
        "nothing changes meanwhile"
    );

    let mut read = saved;
    read.inspected = Some(prepared_choice(
        exact.clone(),
        &[Some("alpha.desktop")],
        &["alpha.desktop"],
    ));
    worker.complete(follow_up.request, None, Ok(read));
    assert!(model.poll());
    assert!(!model.busy());
    assert!(model.type_choice().is_some());
    assert_eq!(
        model.completion().unwrap().save,
        SaveState::Confirmed,
        "the reading keeps what the change's completion said"
    );
    assert!(model.can_change(&exact));
    assert!(model.can_change(&Selection::Browser));

    // A failed reading of it is told, beside the save it followed.
    let request = model.choose(Selection::Browser, "alpha.desktop").unwrap();
    let mut saved = prepared_snapshot();
    saved.inspected = Some(saved.browser.clone());
    worker.complete(request, Some(Ok(())), Ok(saved));
    model.poll();
    let follow_up = model.pending().unwrap().request;
    worker.complete(follow_up, None, Err("catalog unavailable"));
    model.poll();
    let completion = model.completion().unwrap();
    assert!(matches!(completion.command, Command::Choose { .. }));
    assert_eq!(
        completion.read_error.as_deref(),
        Some("catalog unavailable")
    );
    assert_eq!(model.freshness(), Freshness::Retained);
}

#[test]
fn busy_admission_and_unrelated_completions_do_not_replace_the_request() {
    let (mut model, worker) = loaded();
    let request = model.choose(Selection::Browser, "beta.desktop").unwrap();
    assert_eq!(model.refresh(), Err(ActionError::Busy));
    assert_eq!(model.select_type("text/html"), Err(ActionError::Busy));
    assert_eq!(
        model.choose(Selection::Browser, "alpha.desktop"),
        Err(ActionError::Busy)
    );
    assert_eq!(model.reset(Selection::Browser), Err(ActionError::Busy));
    assert_eq!(worker.0.borrow().commands.len(), 2);
    worker.complete(request + 100, Some(Ok(())), Ok(prepared_snapshot()));
    assert!(!model.poll());
    assert_eq!(model.pending().unwrap().request, request);
    assert!(model.completion().is_none());
    worker.complete(request, Some(Err("not saved")), Ok(prepared_snapshot()));
    assert!(model.poll());
    assert!(
        !model.busy(),
        "no type is inspected, so nothing is read again"
    );
    assert_eq!(model.completion().unwrap().request, request);
}

#[test]
fn a_failed_partial_save_displays_actual_defaults_and_keeps_the_failure() {
    let (mut model, worker) = loaded();
    let request = model.choose(Selection::Browser, "beta.desktop").unwrap();
    assert_eq!(model.freshness(), Freshness::Retained);
    assert_eq!(
        default_summary(model.choice(&Selection::Browser).unwrap()),
        DefaultSummary::Shared("alpha.desktop")
    );
    assert!(!model.can_change(&Selection::Browser));
    let mut actual = prepared_snapshot();
    override_choice(&mut actual.browser, &["beta.desktop", "alpha.desktop"]);
    worker.complete(
        request,
        Some(Err("second file could not be saved")),
        Ok(actual.clone()),
    );
    assert!(model.poll());
    assert_eq!(model.snapshot(), Some(&actual));
    assert_eq!(model.freshness(), Freshness::Current);
    assert_eq!(
        default_summary(model.choice(&Selection::Browser).unwrap()),
        DefaultSummary::Different
    );
    assert_eq!(
        model.completion().unwrap().save,
        SaveState::Failed("second file could not be saved".into())
    );
    assert_eq!(model.completion().unwrap().read_error, None);
    assert!(can_reset(&model, &Selection::Browser));
}

#[test]
fn a_failed_readback_retains_old_data_and_requires_refresh_before_any_save() {
    let (mut model, worker) = loaded();
    let old = model.snapshot().unwrap().clone();
    let request = model.choose(Selection::Browser, "beta.desktop").unwrap();
    worker.complete(request, Some(Ok(())), Err("catalog unavailable"));
    model.poll();
    assert_eq!(model.snapshot(), Some(&old));
    assert_eq!(model.freshness(), Freshness::Retained);
    assert_eq!(model.completion().unwrap().save, SaveState::Unconfirmed);
    assert_eq!(
        model.completion().unwrap().read_error.as_deref(),
        Some("catalog unavailable")
    );
    assert_eq!(
        model.choose(Selection::Browser, "alpha.desktop"),
        Err(ActionError::NotCurrent)
    );
    assert!(!can_reset(&model, &Selection::Browser));
    let request = model.refresh().unwrap();
    let mut actual = old;
    override_choice(&mut actual.browser, &["beta.desktop", "beta.desktop"]);
    worker.complete(request, None, Ok(actual));
    model.poll();
    assert_eq!(
        default_summary(model.choice(&Selection::Browser).unwrap()),
        DefaultSummary::Shared("beta.desktop")
    );
    assert!(can_reset(&model, &Selection::Browser));
    let request = model.reset(Selection::Browser).unwrap();
    worker.complete(request, Some(Ok(())), Ok(prepared_snapshot()));
    model.poll();
    assert_eq!(model.completion().unwrap().save, SaveState::Confirmed);
    assert_eq!(
        default_summary(model.choice(&Selection::Browser).unwrap()),
        DefaultSummary::Shared("alpha.desktop")
    );
    assert!(!can_reset(&model, &Selection::Browser));
}

#[test]
fn missing_or_unsupported_defaults_are_named_without_becoming_candidates() {
    let (mut model, worker) = loaded();
    let request = model.refresh().unwrap();
    let mut snapshot = prepared_snapshot();
    override_choice(
        &mut snapshot.browser,
        &["gone.desktop", "unsupported.desktop"],
    );
    snapshot.browser.types[0].default_status = Some(DefaultStatus::Missing);
    snapshot.browser.types[0].omitted = 8;
    snapshot.browser.types[1].default_status = Some(DefaultStatus::Unsupported);
    snapshot.browser.candidates.clear();
    worker.complete(request, None, Ok(snapshot.clone()));
    model.poll();
    assert_eq!(
        model.choose(Selection::Browser, "gone.desktop"),
        Err(ActionError::IneligibleCandidate)
    );
    let browser = model.choice(&Selection::Browser).unwrap();
    assert_eq!(browser, &snapshot.browser);
    assert_eq!(browser.types[0].resolution.user_scope, Some(Scope::User));
    assert_eq!(browser.types[0].omitted, 8);
    assert_eq!(default_summary(browser), DefaultSummary::Different);
    assert!(can_reset(&model, &Selection::Browser));
    assert_eq!(
        default_summary(model.choice(&Selection::Mailer).unwrap()),
        DefaultSummary::NoDefault
    );
    assert!(!can_reset(&model, &Selection::Mailer));
}

#[test]
fn write_success_is_confirmed_only_by_matching_fresh_grouped_readback() {
    let (mut model, worker) = loaded();
    let request = model.choose(Selection::Browser, "beta.desktop").unwrap();
    worker.complete(request, Some(Ok(())), Ok(prepared_snapshot()));
    model.poll();
    assert_eq!(model.completion().unwrap().save, SaveState::Disagrees);
    let request = model.choose(Selection::Browser, "beta.desktop").unwrap();
    let mut saved = prepared_snapshot();
    override_choice(&mut saved.browser, &["beta.desktop", "beta.desktop"]);
    worker.complete(request, Some(Ok(())), Ok(saved));
    model.poll();
    assert_eq!(model.completion().unwrap().save, SaveState::Confirmed);
    assert_eq!(
        default_summary(model.choice(&Selection::Browser).unwrap()),
        DefaultSummary::Shared("beta.desktop")
    );
}

#[test]
fn rejected_admission_preserves_loaded_state_and_invalid_types_never_submit() {
    let (mut model, worker) = loaded();
    worker.0.borrow_mut().reject = Some("worker closed".into());
    assert_eq!(
        model.select_type("text/plain"),
        Err(ActionError::Worker("worker closed".into()))
    );
    assert_eq!(model.kind(), None);
    assert_eq!(model.freshness(), Freshness::Current);
    assert!(!model.busy());
    assert_eq!(worker.0.borrow().commands.len(), 1);
    assert!(matches!(
        model.select_type("not-a-type"),
        Err(ActionError::InvalidType(_))
    ));
    assert_eq!(worker.0.borrow().commands.len(), 1);
    assert_eq!(
        model.choose(Selection::Browser, "../bad.desktop"),
        Err(ActionError::IneligibleCandidate)
    );
    assert_eq!(
        model.choose(Selection::Type("text/plain".into()), "alpha.desktop"),
        Err(ActionError::NotCurrent),
        "a type nobody read cannot be changed"
    );
}

#[test]
fn explicit_empty_override_can_reset_and_an_initial_read_error_has_no_loaded_data() {
    let worker = PreparedWorker::default();
    let mut model = Model::with_worker(worker.clone());
    assert_eq!(
        model.choose(Selection::Browser, "alpha.desktop"),
        Err(ActionError::NotCurrent)
    );
    let request = model.refresh().unwrap();
    worker.complete(request, None, Err("loading"));
    model.poll();
    assert_eq!(model.freshness(), Freshness::Unloaded);
    assert!(model.snapshot().is_none());
    assert_eq!(model.completion().unwrap().save, SaveState::NotRequested);
    let request = model.refresh().unwrap();
    let mut snapshot = prepared_snapshot();
    snapshot.mailer.types[0].resolution.user_choice = Some(String::new());
    snapshot.mailer.types[0].resolution.user_scope = Some(Scope::UserDesktop);
    snapshot.mailer.can_reset = true;
    worker.complete(request, None, Ok(snapshot));
    model.poll();
    assert!(can_reset(&model, &Selection::Mailer));
    let request = model.reset(Selection::Mailer).unwrap();
    worker.complete(request, Some(Ok(())), Ok(prepared_snapshot()));
    model.poll();
    assert_eq!(model.completion().unwrap().save, SaveState::Confirmed);
    assert!(!can_reset(&model, &Selection::Mailer));
    assert_eq!(
        model.reset(Selection::Mailer),
        Err(ActionError::NothingToReset)
    );
}
