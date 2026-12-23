//! The application-choice task's complete UI-facing backend. It owns no
//! widgets, browser navigation, layout or launch policy. A later window feeds
//! commands into this model and paints its state.
use crate::chooser_locale as locale;
use seeddesk_app_file_browser::{
    desktop_service,
    owned_work::RunWorkers,
    resource_choice::{self as wire, ChoiceCall, ChoiceOperation, ChoiceReply, Question},
    shell::{self, launches::Launches},
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{Receiver, TryRecvError},
    Arc,
};
use std::time::{Duration, Instant};

pub const DESKTOP_REQUEST_ENV: &str = "SEEDDESK_DESKTOP_REQUEST";
const STATUS_INTERVAL: Duration = Duration::from_millis(200);
pub fn ticket_in(value: &str) -> Option<&str> {
    wire::valid_ticket(value).then_some(value)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Loading,
    Choosing {
        question: Question,
        selected: Option<usize>,
        persist: bool,
    },
    HandingOff {
        question: Question,
    },
    Completed {
        application: String,
        saved: bool,
        warning: Option<String>,
    },
    Cancelled,
    Failed {
        reason: String,
    },
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Claim,
    Refresh,
    Cancel,
    Acknowledge,
}

/// Never resend a timed-out Select; use Refresh to observe its durable outcome.
pub struct Backend {
    ticket: String,
    pub state: State,
    workers: RunWorkers,
    work: Option<Receiver<Result<ChoiceReply, desktop_service::NoAnswer>>>,
    cancelled: Arc<AtomicBool>,
    wake: Arc<dyn Fn() + Send + Sync>,
    claimed: bool,
    launches: Launches<Confirmation>,
    refresh_at: Option<Instant>,
}
struct Confirmation {
    index: usize,
    persist: bool,
}
impl Backend {
    pub fn new(
        ticket: &str,
        workers: RunWorkers,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, String> {
        if ticket_in(ticket).is_none() {
            return Err("That application choice ticket is invalid.".into());
        }
        Ok(Self {
            ticket: ticket.into(),
            state: State::Loading,
            workers,
            work: None,
            cancelled: Arc::new(AtomicBool::new(false)),
            wake,
            claimed: false,
            launches: Launches::default(),
            refresh_at: None,
        })
    }
    pub fn busy(&self) -> bool {
        self.work.is_some() || !self.launches.is_empty()
    }
    /// Submit one command after the prior command's callback has been read.
    /// Refresh is safe while handing off; the desktop never launches twice.
    pub fn command(&mut self, command: Command) -> Result<(), String> {
        if matches!(command, Command::Cancel) {
            self.cancelled.store(true, Ordering::Release);
            self.launches.retain(|_| false);
            self.refresh_at = None;
            self.state = State::Cancelled;
            return if self.work.is_none() {
                self.start(ChoiceOperation::Cancel)
            } else {
                Ok(())
            };
        }
        if self.cancelled.load(Ordering::Acquire) {
            return Err(locale::text("This application choice was cancelled.").into());
        }
        if self.busy() {
            return Err(locale::text("The application choice is still being checked.").into());
        }
        let operation = match command {
            Command::Claim if !self.claimed => ChoiceOperation::Claim,
            Command::Refresh if self.claimed => ChoiceOperation::Status,
            Command::Cancel => ChoiceOperation::Cancel,
            Command::Acknowledge
                if matches!(self.state, State::Completed { .. } | State::Failed { .. }) =>
            {
                ChoiceOperation::Acknowledge
            }
            _ => {
                return Err(locale::text(
                    "That action is not available for this application choice.",
                )
                .into())
            }
        };
        self.start(operation)
    }
    fn start(&mut self, operation: ChoiceOperation) -> Result<(), String> {
        self.refresh_at = None;
        let ticket = self.ticket.clone();
        let wake = self.wake.clone();
        let cancelled = self.cancelled.clone();
        let sent = operation.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        self.workers
            .spawn("resource-choice", move || {
                let reply = exchange(&ticket, operation);
                if cancelled.load(Ordering::Acquire) {
                    let _ = exchange(&ticket, ChoiceOperation::Cancel);
                }
                let _ = tx.send(reply);
                wake();
            })
            .map_err(|error| {
                locale::detail(
                    "The application choice could not be checked.",
                    &error.to_string(),
                )
            })?;
        self.work = Some(rx);
        if let ChoiceOperation::Select { .. } = sent {
            let State::Choosing { question, .. } = &self.state else {
                unreachable!()
            };
            self.state = State::HandingOff {
                question: question.clone(),
            };
        }
        Ok(())
    }
    /// Call directly from the confirming physical input event. The shared
    /// shell helper obtains the compositor's token and preserves its ordinary
    /// bound; a missing token explicitly submits a background handoff.
    pub fn confirm_from_input<A: shell::Application>(
        &mut self,
        desk: &mut shell::Desk<A>,
        window: shell::WindowId,
        index: usize,
        persist: bool,
    ) -> Result<(), String> {
        if self.busy() {
            return Err(locale::text("The application choice is still being checked.").into());
        }
        self.select(index, persist)?;
        self.launches
            .ask(desk, window, None, Confirmation { index, persist });
        Ok(())
    }
    /// Include this in the window loop's ordinary wait calculation.
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        self.launches
            .wait(now)
            .into_iter()
            .chain(self.refresh_at.map(|at| at.saturating_duration_since(now)))
            .min()
    }
    /// Update the local highlight without performing a launch or a save.
    pub fn select(&mut self, index: usize, persist: bool) -> Result<(), String> {
        if self.busy() {
            return Err(locale::text("The application choice is still being checked.").into());
        }
        let State::Choosing {
            question,
            selected,
            persist: remember,
        } = &mut self.state
        else {
            return Err(locale::text("This choice is not ready yet.").into());
        };
        if index >= question.handlers.len() {
            return Err(locale::text("Choose an application from the list.").into());
        }
        *selected = Some(index);
        *remember = persist;
        Ok(())
    }
    /// Consume an asynchronous callback. `true` means the view should redraw.
    /// HandingOff remains explicit until a later Refresh returns completion.
    pub fn poll(&mut self) -> bool {
        self.poll_at(Instant::now())
    }
    pub fn poll_at(&mut self, now: Instant) -> bool {
        let mut changed = false;
        if self.work.is_none() && self.refresh_at.is_some_and(|at| at <= now) {
            if let Err(reason) = self.start(ChoiceOperation::Status) {
                self.state = State::Failed { reason };
                changed = true;
            }
        }
        if self.work.is_none() {
            for (confirmation, token) in self.launches.ready(now) {
                changed = true;
                let operation = match &self.state {
                    State::Choosing { question, .. } => confirmation_operation(
                        question,
                        confirmation.index,
                        confirmation.persist,
                        token,
                    ),
                    _ => Err(locale::text("This application choice is no longer ready.").into()),
                };
                if let Err(reason) = operation.and_then(|operation| self.start(operation)) {
                    self.state = State::Failed { reason };
                }
            }
        }
        let Some(work) = self.work.as_ref() else {
            return changed;
        };
        let reply = match work.try_recv() {
            Ok(reply) => reply,
            Err(TryRecvError::Empty) => return changed,
            Err(TryRecvError::Disconnected) => Err(desktop_service::NoAnswer::Unreachable(
                locale::text("The application choice could not be checked.").into(),
            )),
        };
        self.work = None;
        if self.cancelled.load(Ordering::Acquire) {
            self.state = State::Cancelled;
            return true;
        }
        match reply {
            Ok(reply) => self.apply_at(reply, now),
            Err(desktop_service::NoAnswer::StillWorking(_))
                if matches!(self.state, State::HandingOff { .. }) =>
            {
                self.refresh_at = Some(now + STATUS_INTERVAL);
            }
            Err(desktop_service::NoAnswer::StillWorking(_)) => {
                self.state = State::Failed {
                    reason: locale::text(
                        "SeedDesk did not answer in time. Close this window and open it again.",
                    )
                    .into(),
                }
            }
            Err(desktop_service::NoAnswer::Unreachable(reason)) => {
                self.state = State::Failed { reason }
            }
        }
        true
    }
    fn apply_at(&mut self, reply: ChoiceReply, now: Instant) {
        self.refresh_at = None;
        match reply {
            ChoiceReply::Asked { question } if question.valid() => {
                self.claimed = true;
                self.state = State::Choosing {
                    question,
                    selected: None,
                    persist: false,
                };
            }
            ChoiceReply::Asked { .. } => {
                self.state = State::Failed {
                    reason: locale::text(
                        "SeedDesk sent a list of applications that cannot be used.",
                    )
                    .into(),
                }
            }
            ChoiceReply::HandingOff => {
                if let State::Choosing { question, .. } = &self.state {
                    self.state = State::HandingOff {
                        question: question.clone(),
                    };
                }
                self.refresh_at = Some(now + STATUS_INTERVAL);
            }
            ChoiceReply::Completed {
                application,
                saved,
                warning,
            } => {
                self.state = State::Completed {
                    application,
                    saved,
                    warning,
                }
            }
            ChoiceReply::Cancelled => self.state = State::Cancelled,
            ChoiceReply::Unavailable { reason } => self.state = State::Failed { reason },
        }
    }
}
fn confirmation_operation(
    question: &Question,
    index: usize,
    persist: bool,
    activation_token: Option<String>,
) -> Result<ChoiceOperation, String> {
    let handler = question
        .handlers
        .get(index)
        .ok_or_else(|| locale::text("Choose an application from the list."))?;
    Ok(ChoiceOperation::Select {
        kind: handler.kind,
        program: handler.program.clone(),
        persist,
        activation_token,
    })
}
impl Drop for Backend {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        self.launches.retain(|_| false);
        if self.work.is_none() && self.claimed && !matches!(self.state, State::Cancelled) {
            let ticket = self.ticket.clone();
            let _ = self.workers.spawn("resource-choice-close", move || {
                let _ = exchange(&ticket, ChoiceOperation::Cancel);
            });
        }
    }
}
fn exchange(
    ticket: &str,
    operation: ChoiceOperation,
) -> Result<ChoiceReply, desktop_service::NoAnswer> {
    let body = serde_json::to_vec(&ChoiceCall {
        service: wire::CHOICE_SERVICE.into(),
        version: wire::VERSION,
        ticket: ticket.into(),
        operation,
    })
    .map_err(|error| desktop_service::NoAnswer::Unreachable(error.to_string()))?;
    let reply = desktop_service::call_for_answer(&body).map_err(|error| match error {
        desktop_service::NoAnswer::Unreachable(reason) => {
            desktop_service::NoAnswer::Unreachable(locale::detail(
                "SeedDesk could not be reached about this application choice.",
                &reason,
            ))
        }
        working @ desktop_service::NoAnswer::StillWorking(_) => working,
    })?;
    serde_json::from_slice(&reply).map_err(|_| {
        desktop_service::NoAnswer::Unreachable(
            locale::text(
                "This SeedDesk answers application choices differently than File Explorer expects. Close this window and try again.",
            )
            .into(),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wire::ProgramKind;
    fn question() -> Question {
        Question {
            resource: wire::Resource::Uri {
                uri: b"https://example.test/a%2Fb?x=1&y=2".to_vec(),
            },
            mime_type: "x-scheme-handler/https".into(),
            handlers: vec![wire::Handler {
                kind: ProgramKind::Entry,
                program: "org.example.Browser".into(),
                name: "Browser".into(),
                detail: String::new(),
                claims: true,
                default: true,
                sandbox: None,
            }],
            writable: false,
            omitted: 0,
            remember: Default::default(),
        }
    }
    #[test]
    fn an_empty_ready_catalog_remains_a_cancellable_resource_choice() {
        let mut backend = Backend::new(
            "resource-choice:0123456789abcdef0123456789abcdef",
            RunWorkers::default(),
            Arc::new(|| {}),
        )
        .unwrap();
        let mut question = question();
        question.handlers.clear();
        assert!(question.valid());
        backend.apply_at(
            ChoiceReply::Asked {
                question: question.clone(),
            },
            Instant::now(),
        );
        assert_eq!(
            backend.state,
            State::Choosing {
                question,
                selected: None,
                persist: false,
            }
        );
        assert!(backend.select(0, true).is_err());
        backend.apply_at(ChoiceReply::Cancelled, Instant::now());
        assert_eq!(backend.state, State::Cancelled);
    }
    #[test]
    fn backend_keeps_exact_resource_and_separates_highlight_handoff_and_persistence() {
        let mut backend = Backend::new(
            "resource-choice:0123456789abcdef0123456789abcdef",
            RunWorkers::default(),
            Arc::new(|| {}),
        )
        .unwrap();
        backend.apply_at(
            ChoiceReply::Asked {
                question: question(),
            },
            Instant::now(),
        );
        backend.select(0, true).unwrap();
        assert!(matches!(
            &backend.state,
            State::Choosing {
                selected: Some(0),
                persist: true,
                ..
            }
        ));
        backend.apply_at(ChoiceReply::HandingOff, Instant::now());
        assert!(matches!(backend.state, State::HandingOff { .. }));
        backend.apply_at(
            ChoiceReply::Completed {
                application: "Browser".into(),
                saved: false,
                warning: Some("The choice could not be saved.".into()),
            },
            Instant::now(),
        );
        assert!(matches!(
            backend.state,
            State::Completed {
                saved: false,
                warning: Some(_),
                ..
            }
        ));
        backend.claimed = false;
    }
    #[test]
    fn backend_rejects_wrong_task_ticket_and_invalid_handler_selection() {
        assert!(Backend::new(
            "file-chooser:0123456789abcdef0123456789abcdef",
            RunWorkers::default(),
            Arc::new(|| {})
        )
        .is_err());
        let mut backend = Backend::new(
            "resource-choice:0123456789abcdef0123456789abcdef",
            RunWorkers::default(),
            Arc::new(|| {}),
        )
        .unwrap();
        assert!(backend.select(0, false).is_err());
        backend.apply_at(
            ChoiceReply::Asked {
                question: question(),
            },
            Instant::now(),
        );
        assert!(backend.select(1, false).is_err());
        backend.claimed = false;
    }
    #[test]
    fn confirmation_command_preserves_exact_compositor_token_and_explicit_absence() {
        let question = question();
        for token in [None, Some("exact-compositor-token".to_owned())] {
            let operation = confirmation_operation(&question, 0, true, token.clone()).unwrap();
            assert!(
                matches!(operation,ChoiceOperation::Select{activation_token,..} if activation_token==token)
            );
        }
        assert!(confirmation_operation(&question, 1, true, None).is_err());
    }
    #[test]
    fn handing_off_owns_its_status_schedule_until_completion() {
        let now = Instant::now();
        let mut backend = Backend::new(
            "resource-choice:0123456789abcdef0123456789abcdef",
            RunWorkers::default(),
            Arc::new(|| {}),
        )
        .unwrap();
        backend.apply_at(
            ChoiceReply::Asked {
                question: question(),
            },
            now,
        );
        backend.apply_at(ChoiceReply::HandingOff, now);
        assert_eq!(backend.wait(now), Some(STATUS_INTERVAL));
        assert_eq!(backend.wait(now + STATUS_INTERVAL), Some(Duration::ZERO));
        backend.apply_at(
            ChoiceReply::Completed {
                application: "Browser".into(),
                saved: false,
                warning: None,
            },
            now + STATUS_INTERVAL,
        );
        assert_eq!(backend.wait(now + STATUS_INTERVAL), None);
        backend.claimed = false;
    }
}
