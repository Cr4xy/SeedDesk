//! Non-GUI client and worker model for the opt-in live-window layout policy.
//! Call refresh on opening or Retry, choose on deliberate edits, and poll only
//! for admitted work. There is no periodic query or per-focus preference write.
use super::{
    service,
    work::{Job as WorkJob, Lane},
};
use crate::localization::Failure;
use seeddesk_app_storage::owned_work::{Completion, WorkerReply};
use seeddesk_app_ui::inventory::WorkSnapshot;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Global,
    PerWindow,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Global,
    Ready,
    NoKeyboard,
    NoFocus,
    Protected,
    Applying,
    Rejected,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Settings {
    pub mode: Mode,
    pub status: Status,
}

#[derive(Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum Request {
    QueryLayoutMemory {
        service: &'static str,
        version: u32,
    },
    SetLayoutMemory {
        service: &'static str,
        version: u32,
        mode: Mode,
    },
}

#[derive(Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum Reply {
    LayoutMemory {
        version: u32,
        #[serde(flatten)]
        settings: Settings,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

fn call(request: &Request) -> Result<Settings, Failure> {
    let changes = matches!(request, Request::SetLayoutMemory { .. });
    match service::call_keyboard(request, changes, "layout memory")? {
        Reply::LayoutMemory {
            version: 1,
            settings,
        } => Ok(settings),
        Reply::Unavailable { version: 1, reason } => Err(Failure::External(reason)),
        Reply::LayoutMemory { version, .. } | Reply::Unavailable { version, .. } => {
            Err(service::version_mismatch("layout memory service", version))
        }
    }
}

/// Must be called on a worker thread, never on the window thread.
pub fn query() -> Result<Settings, Failure> {
    call(&Request::QueryLayoutMemory {
        service: "keyboard",
        version: 1,
    })
}

/// Persists only the mode (window choices stay in login memory); uncertain replies are never
/// treated as confirmed.
pub fn set(mode: Mode) -> Result<Settings, Failure> {
    call(&Request::SetLayoutMemory {
        service: "keyboard",
        version: 1,
        mode,
    })
}

#[derive(Clone)]
enum Job {
    Query,
    Set(Mode),
}

impl WorkJob for Job {
    type Answer = Result<Settings, Failure>;
    fn control(&self) -> String {
        "keyboard.layout_memory".to_owned()
    }
    fn run(self) -> Self::Answer {
        match self {
            Self::Query => query(),
            Self::Set(mode) => set(mode),
        }
    }
}

/// Ready for the keyboard page to own. The confirmed value stays available
/// during a new operation, and an older result cannot replace newer intent.
#[derive(Default)]
pub struct Model {
    pub confirmed: Option<Settings>,
    pub requested: Option<Mode>,
    pub failure: Option<Failure>,
    work: Lane<Job>,
}

impl Model {
    pub fn refresh(&mut self) {
        // A refresh must not displace a queued explicit preference edit.
        if !self.work.busy() {
            self.failure = None;
            self.work.submit(Job::Query);
        }
    }

    pub fn choose(&mut self, mode: Mode) {
        self.requested = Some(mode);
        self.failure = None;
        self.work.submit(Job::Set(mode));
    }

    pub fn busy(&self) -> bool {
        self.work.busy()
    }
    pub fn work(&self) -> Option<&WorkSnapshot> {
        self.work.work()
    }

    /// Fold worker completions on the window's ordinary wakeup. Closing the
    /// view drops its observation; already admitted desktop work can finish.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Some((job, reply, token)) = self.work.receive() {
            let current = self.work.queued.is_empty();
            let completion = match reply {
                WorkerReply::Answer(Ok(settings)) => {
                    if current {
                        self.confirmed = Some(settings);
                        self.requested = None;
                        self.failure = None;
                    }
                    Completion::Succeeded
                }
                failure => {
                    if current {
                        self.requested = None;
                        self.failure = Some(match failure {
                            WorkerReply::Answer(Err(reason)) => reason,
                            _ => service::transport_failure(
                                "uncertain: layout policy worker ended without an answer".into(),
                                service::UNREACHABLE,
                                matches!(job, Job::Set(_)),
                            ),
                        });
                    }
                    Completion::Failed
                }
            };
            self.work.accept(token, completion);
            changed = true;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_settings_ui::test_support::{command_by_name, with_language, ControlledLane};
    use std::rc::Rc;

    #[test]
    fn layout_memory_wire_matches_desktop_and_reports_refusal() {
        service::stand_a_desktop_up(|body| {
            assert_eq!(body, br#"{"operation":"set_layout_memory","service":"keyboard","version":1,"mode":"per_window"}"#);
            Ok(br#"{"result":"layout_memory","version":1,"mode":"per_window","status":"no_focus"}"#.to_vec())
        });
        assert_eq!(
            set(Mode::PerWindow).unwrap(),
            Settings {
                mode: Mode::PerWindow,
                status: Status::NoFocus
            }
        );
        service::stand_a_desktop_up(|body| {
            assert_eq!(
                body,
                br#"{"operation":"query_layout_memory","service":"keyboard","version":1}"#
            );
            Ok(br#"{"result":"unavailable","version":1,"reason":"Keyboard unavailable"}"#.to_vec())
        });
        assert_eq!(query().unwrap_err().render(), "Keyboard unavailable");
    }

    #[test]
    fn latest_mode_waits_for_owned_worker_and_never_polls_when_idle() {
        let sent = ControlledLane::new();
        let mut model = Model::default();
        model.work.start = sent.starter();
        model.refresh();
        model.choose(Mode::PerWindow);
        model.choose(Mode::Global);
        model.refresh();
        assert_eq!(sent.len(), 1);
        sent.reply(
            0,
            Ok(Settings {
                mode: Mode::PerWindow,
                status: Status::Ready,
            }),
        );
        assert!(model.poll());
        assert_eq!(model.confirmed, None, "stale query is not confirmed");
        assert_eq!(sent.len(), 2);
        sent.with_calls(|calls| assert!(matches!(calls[1].0, Job::Set(Mode::Global))));
        sent.reply(
            1,
            Ok(Settings {
                mode: Mode::Global,
                status: Status::Global,
            }),
        );
        assert!(model.poll());
        assert_eq!(model.confirmed.unwrap().mode, Mode::Global);
        assert!(!model.busy());
        assert!(!model.poll());
        assert_eq!(sent.len(), 2);
        model.choose(Mode::PerWindow);
        sent.reply(2, Err(Failure::External("Refused".into())));
        assert!(model.poll());
        assert_eq!(model.confirmed.unwrap().mode, Mode::Global);
        assert_eq!(model.failure.unwrap().render(), "Refused");
    }

    #[test]
    fn keyboard_app_owns_initial_query_change_and_idle_lifetime() {
        let mut app = super::super::fixture::app();
        assert_eq!(app.layout_memory_mode(), Some(Mode::Global));
        assert!(!app.layout_memory_busy());
        app.choose_layout_memory(Mode::PerWindow);
        assert_eq!(app.layout_memory_mode(), Some(Mode::PerWindow));
        assert_eq!(app.layout_memory.confirmed.unwrap().status, Status::Ready);
        assert!(app.layout_memory_failure().is_none());
        assert!(!app.poll());
        app.choose_layout_memory(Mode::Global);
        assert_eq!(app.layout_memory_mode(), Some(Mode::Global));
        assert!(!app.layout_memory_busy());
    }

    #[test]
    fn initial_query_failure_retries_only_through_the_actual_command() {
        use super::super::app::App;
        use seeddesk_app_drawing::text::Text;
        use seeddesk_locale::Language;
        use std::cell::Cell;

        with_language(Language::English, || {
            let queries = Rc::new(Cell::new(0));
            let observed = queries.clone();
            service::stand_a_desktop_up(move |body| {
                let request: serde_json::Value = serde_json::from_slice(body).unwrap();
                if request["operation"] == "query" {
                    return Ok(service::keyboard_answer(&service::Settings {
                        layout: "de".into(),
                        default_layout: "de".into(),
                        ..service::Settings::default()
                    }));
                }
                assert_eq!(
                    request,
                    serde_json::json!({
                        "operation":"query_layout_memory", "service":"keyboard", "version":1,
                    }),
                    "retry must query, never set an unknown preference"
                );
                observed.set(observed.get() + 1);
                let answer = match observed.get() {
                    1 => serde_json::json!({
                        "result":"unavailable", "version":1, "reason":"Initial query refused",
                    }),
                    2 => serde_json::json!({
                        "result":"unavailable", "version":1, "reason":"Retry query refused",
                    }),
                    3 => serde_json::json!({
                        "result":"layout_memory", "version":1, "mode":"per_window", "status":"ready",
                    }),
                    _ => panic!("only deliberate retries may ask again"),
                };
                Ok(serde_json::to_vec(&answer).unwrap())
            });
            let mut app = App::new(Text::new().expect("the app's own font"));
            let in_use = app.in_use.clone();
            let options = app.options.clone();
            let command =
                |app: &App, name: &str| command_by_name(&app.command_table(), name).clone();
            let assert_unknown = |app: &App| {
                assert_eq!(app.layout_memory_mode(), None);
                for name in [
                    "Use the same layout in all windows",
                    "Remember a layout for each open window",
                ] {
                    let choice = command(app, name);
                    assert!(!choice.enabled && !choice.checked);
                }
            };
            let retry = command(&app, "Retry layout preference").action;
            assert_unknown(&app);
            assert!(app.message.is_trouble());
            assert_eq!(app.message.text(), "Initial query refused");
            assert!(command(&app, "Retry layout preference").enabled);
            for _ in 0..3 {
                assert!(!app.poll());
            }
            assert_eq!(queries.get(), 1);

            let admitted = ControlledLane::new();
            app.layout_memory.work.start = admitted.starter();
            for attempt in 0..2 {
                assert_eq!(command(&app, "Retry layout preference").action, retry);
                assert!(app.run_table_command(retry));
                assert!(app.layout_memory_busy());
                assert_unknown(&app);
                assert!(!app.message.is_trouble());
                assert!(!command(&app, "Retry layout preference").enabled);
                assert!(!app.run_table_command(retry));
                assert!(!app.poll());
                assert_eq!(admitted.len(), 1, "one owned query only");
                let (job, send) = admitted.pop_first();
                assert!(matches!(job, Job::Query));
                send.send(job.run()).unwrap();
                assert!(app.poll());
                assert!(!app.layout_memory_busy());
                assert_eq!(queries.get(), attempt + 2);
                if attempt == 0 {
                    assert_unknown(&app);
                    assert_eq!(app.message.text(), "Retry query refused");
                    assert!(app.message.is_trouble());
                    assert!(command(&app, "Retry layout preference").enabled);
                    for _ in 0..3 {
                        assert!(!app.poll());
                    }
                    assert_eq!(queries.get(), 2);
                }
            }
            assert_eq!(app.layout_memory_mode(), Some(Mode::PerWindow));
            assert!(app.layout_memory_failure().is_none());
            assert!(!app.message.is_trouble());
            assert!(!command(&app, "Retry layout preference").enabled);
            assert!(!app.run_table_command(retry));
            assert!(command(&app, "Use the same layout in all windows").enabled);
            let chosen = command(&app, "Remember a layout for each open window");
            assert!(chosen.enabled && chosen.checked);
            assert!(!command(&app, "Use the same layout in all windows").checked);
            assert_eq!(app.in_use, in_use);
            assert_eq!(app.options, options);
            assert!(admitted.is_empty());
            assert!(!app.poll());
            assert_eq!(queries.get(), 3);
        });
    }

    #[test]
    fn requested_command_choice_is_marked_pending_and_failure_restores_confirmed_choice() {
        use seeddesk_locale::Language;
        with_language(Language::English, || {
            let mut app = super::super::fixture::app();
            let sent = ControlledLane::new();
            app.layout_memory.work.start = sent.starter();
            let choice = |app: &super::super::app::App, name: &str| {
                command_by_name(&app.command_table(), name).clone()
            };
            let global = "Use the same layout in all windows";
            let per_window = "Remember a layout for each open window";
            assert!(app.run_table_command(choice(&app, per_window).action));
            assert_eq!(app.layout_memory_mode(), Some(Mode::Global));
            assert_eq!(app.layout_memory.requested, Some(Mode::PerWindow));
            assert!(app.layout_memory_busy());
            let pending = choice(&app, per_window);
            assert!(pending.checked && pending.enabled);
            assert_eq!(pending.detail, "Updating layout preference…");
            assert!(!choice(&app, global).checked);
            sent.reply_last(Err(Failure::External("Refused".into())));
            assert!(app.poll());
            assert!(!app.layout_memory_busy());
            assert_eq!(app.layout_memory_failure().unwrap().render(), "Refused");
            assert!(choice(&app, global).checked);
            assert!(!choice(&app, per_window).checked);
            assert!(choice(&app, per_window).detail.is_empty());
        });
    }
}
