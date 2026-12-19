//! Manager socket exchanges, independent of the ordered filesystem lane.
use super::*;
use smithay_client_toolkit::reexports::calloop::ping::{make_ping, Ping};

const CAPACITY: usize = 16;

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum ManagerAction {
    Cancel {
        chat: String,
        proposal: String,
    },
    Accept {
        operation: String,
        digest: String,
    },
    Stop {
        oid: String,
        attempt: u32,
    },
    ApproveDependency {
        commit_oid: String,
        kind: seeddesk_workflow::merge_manager_protocol::DependencyApprovalKind,
        ecosystem: String,
        name: String,
        version: String,
        sha256: String,
        criteria: Option<String>,
    },
    DeclineDependency {
        commit_oid: String,
    },
}

pub(super) struct Request {
    pub(super) serial: u64,
    pub(super) socket: PathBuf,
    pub(super) action: ManagerAction,
}

pub(super) struct Outcome {
    pub(super) serial: u64,
    pub(super) action: ManagerAction,
    pub(super) result: Result<()>,
}

pub(super) struct ManagerOperations {
    sender: Option<SyncSender<Request>>,
    worker: Option<thread::JoinHandle<()>>,
    receiver: Receiver<Outcome>,
    pending: BTreeMap<ManagerAction, u64>,
    next_serial: u64,
    pub(super) pressed: Option<(ClickTarget, Option<ManagerAction>)>,
    drawn: std::cell::RefCell<Vec<(ClickTarget, ManagerAction)>>,
}

impl ManagerOperations {
    pub(super) fn start(event_loop: &EventLoop<'static, Mutator>) -> Result<Self> {
        let (ping, source) = make_ping()?;
        event_loop
            .handle()
            .insert_source(source, |_, _, window| {
                window.poll_manager_operations();
            })
            .map_err(|error| anyhow::anyhow!("register manager completions: {error}"))?;
        Self::with_executor(ping, |request| match &request.action {
            ManagerAction::Cancel { proposal, .. } => withdraw_proposal(&request.socket, proposal),
            ManagerAction::Accept { operation, digest } => {
                accept_unexpected_repair_decision(&request.socket, operation, digest)
            }
            ManagerAction::Stop { oid, attempt } => {
                stop_manager_validation(&request.socket, oid, *attempt)
            }
            ManagerAction::ApproveDependency {
                commit_oid,
                kind,
                ecosystem,
                name,
                version,
                sha256,
                criteria,
            } => approve_dependency_release(
                &request.socket,
                commit_oid,
                *kind,
                ecosystem,
                name,
                version,
                sha256,
                criteria.as_deref(),
            ),
            ManagerAction::DeclineDependency { commit_oid } => {
                decline_dependency_landing(&request.socket, commit_oid)
            }
        })
    }

    fn with_executor(
        ping: Ping,
        execute: impl Fn(&Request) -> Result<()> + Send + 'static,
    ) -> Result<Self> {
        let (sender, requests) = mpsc::sync_channel::<Request>(CAPACITY);
        let (results, receiver) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("mutator-manager-operations".to_owned())
            .spawn(move || {
                while let Ok(request) = requests.recv() {
                    let result = execute(&request);
                    // Window closure discards answers, never an admitted action.
                    let _ = results.send(Outcome {
                        serial: request.serial,
                        action: request.action,
                        result,
                    });
                    ping.ping();
                }
            })
            .context("start manager operation worker")?;
        Ok(Self {
            sender: Some(sender),
            worker: Some(worker),
            receiver,
            pending: BTreeMap::new(),
            next_serial: 0,
            pressed: None,
            drawn: Default::default(),
        })
    }

    /// Test and footage fixture without a socket worker: the caller handles admitted requests and
    /// sends outcomes for `Mutator::poll_manager_operations`.
    #[cfg(test)]
    pub(super) fn answered_by_caller() -> (Self, Receiver<Request>, Sender<Outcome>) {
        let (sender, requests) = mpsc::sync_channel::<Request>(CAPACITY);
        let (results, receiver) = mpsc::channel();
        (
            Self {
                sender: Some(sender),
                worker: None,
                receiver,
                pending: BTreeMap::new(),
                next_serial: 0,
                pressed: None,
                drawn: Default::default(),
            },
            requests,
            results,
        )
    }

    fn next_current(&mut self) -> Option<Outcome> {
        while let Ok(outcome) = self.receiver.try_recv() {
            if self.pending.get(&outcome.action) == Some(&outcome.serial) {
                self.pending.remove(&outcome.action);
                return Some(outcome);
            }
        }
        None
    }

    fn admit(&mut self, socket: PathBuf, action: ManagerAction) -> Result<()> {
        if self.pending.contains_key(&action) {
            return Ok(());
        }
        self.next_serial = self
            .next_serial
            .checked_add(1)
            .context("manager operation serial exhausted")?;
        let serial = self.next_serial;
        // Include completed-but-unobserved answers in the bound.
        anyhow::ensure!(
            self.pending.len() < CAPACITY,
            "The merge manager is busy. Try again."
        );
        self.sender
            .as_ref()
            .context("The merge manager is busy. Try again.")?
            .try_send(Request {
                serial,
                socket,
                action: action.clone(),
            })
            .map_err(|_| anyhow::anyhow!("The merge manager is busy. Try again."))?;
        self.pending.insert(action, serial);
        Ok(())
    }
}

impl Drop for ManagerOperations {
    fn drop(&mut self) {
        // Closing admission lets the worker drain every accepted request.
        // Teardown waits after window dispatch has ended, so process exit
        // cannot interrupt a press whose socket exchange is still pending.
        self.sender.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Mutator {
    pub(super) fn manager_action(&self, target: ClickTarget) -> Option<ManagerAction> {
        match target {
            ClickTarget::Candidate(CandidateAction::CancelMerge) => {
                let chat = self.chats.get(self.active_chat?)?.identity().to_owned();
                let proposal = withdrawable_queued_proposal_id(
                    self.merge_manager_model.snapshot.as_deref()?,
                    &chat,
                )?
                .to_owned();
                Some(ManagerAction::Cancel { chat, proposal })
            }
            ClickTarget::AcceptUnexpectedRepair => {
                let ManagerPhase::AwaitingUnexpectedRepairDecision {
                    operation_id,
                    diff_sha256,
                    ..
                } = self.merge_manager_model.unexpected_repair_decision()?
                else {
                    return None;
                };
                Some(ManagerAction::Accept {
                    operation: operation_id.clone(),
                    digest: diff_sha256.clone(),
                })
            }
            ClickTarget::StopManagerValidation => {
                let stoppable = self.merge_manager_model.stoppable_validation()?;
                Some(ManagerAction::Stop {
                    oid: stoppable.oid,
                    attempt: stoppable.attempt,
                })
            }
            ClickTarget::ApproveDependencyRelease(index) => {
                let question = self.merge_manager_model.dependency_approval()?;
                let release = question.releases.get(index)?;
                if !release.listed {
                    return None;
                }
                let criteria = match release.kind {
                    seeddesk_workflow::merge_manager_protocol::DependencyApprovalKind::YoungRelease => None,
                    seeddesk_workflow::merge_manager_protocol::DependencyApprovalKind::UnestablishedCrate => {
                        release.criteria.first().cloned()
                    }
                };
                Some(ManagerAction::ApproveDependency {
                    commit_oid: question.commit_oid.clone(),
                    kind: release.kind,
                    ecosystem: release.ecosystem.clone(),
                    name: release.name.clone(),
                    version: release.version.clone(),
                    sha256: release.sha256.clone(),
                    criteria,
                })
            }
            ClickTarget::DeclineDependencyLanding => {
                let question = self.merge_manager_model.dependency_approval()?;
                if question.decline_operation_id.is_some() {
                    return None;
                }
                Some(ManagerAction::DeclineDependency {
                    commit_oid: question.commit_oid.clone(),
                })
            }
            _ => None,
        }
    }

    pub(super) fn record_drawn_manager_actions(&self) {
        let mut drawn = Vec::new();
        for target in [
            ClickTarget::Candidate(CandidateAction::CancelMerge),
            ClickTarget::AcceptUnexpectedRepair,
            ClickTarget::StopManagerValidation,
            ClickTarget::DeclineDependencyLanding,
        ] {
            if let Some(action) = self.manager_action(target) {
                drawn.push((target, action));
            }
        }
        if let Some(question) = self.merge_manager_model.dependency_approval() {
            for index in 0..question.releases.len() {
                let target = ClickTarget::ApproveDependencyRelease(index);
                if let Some(action) = self.manager_action(target) {
                    drawn.push((target, action));
                }
            }
        }
        *self.workers.manager_operations.drawn.borrow_mut() = drawn;
    }

    pub(super) fn drawn_manager_action(&self, target: ClickTarget) -> Option<ManagerAction> {
        self.workers
            .manager_operations
            .drawn
            .borrow()
            .iter()
            .find(|(drawn_target, _)| *drawn_target == target)
            .map(|(_, action)| action.clone())
    }

    pub(super) fn manager_action_pending(&self, target: ClickTarget) -> bool {
        self.manager_action(target).is_some_and(|action| {
            self.workers
                .manager_operations
                .pending
                .contains_key(&action)
        })
    }

    pub(super) fn queue_manager_action(&mut self, target: ClickTarget) {
        let action = match self.workers.manager_operations.pressed.take() {
            Some((pressed, action)) if pressed == target => action,
            _ => self.manager_action(target),
        };
        let Some(action) = action else {
            return;
        };
        if self
            .workers
            .manager_operations
            .pending
            .contains_key(&action)
        {
            return;
        }
        if let Some(socket) = self.merge_manager.socket_path.clone() {
            if let Err(error) = self.workers.manager_operations.admit(socket, action) {
                self.notice = Some(Notice::raw(format!("{error:#}")));
            }
        } else {
            self.notice = Some(Notice::navigation_text(match action {
                ManagerAction::Cancel { .. } => "notice.manager_cancel_unavailable",
                ManagerAction::Accept { .. } => "notice.manager_accept_unavailable",
                ManagerAction::Stop { .. } => "notice.manager_stop_unavailable",
                ManagerAction::ApproveDependency { .. } => {
                    "notice.manager_dependency_approve_unavailable"
                }
                ManagerAction::DeclineDependency { .. } => {
                    "notice.manager_dependency_decline_unavailable"
                }
            }));
        }
        self.frames.invalidate();
    }

    pub(super) fn poll_manager_operations(&mut self) {
        while let Some(outcome) = self.workers.manager_operations.next_current() {
            match (outcome.action, outcome.result) {
                (ManagerAction::Cancel { chat, proposal }, Ok(())) => {
                    let _ = diagnostic_line(format!(
                        "mutator_queued_merge_cancelled chat={chat} proposal={proposal}\n"
                    ));
                    if let Some(index) =
                        self.chats.iter().position(|entry| entry.identity() == chat)
                    {
                        if self.chats[index].shared.host.is_some() {
                            if let Err(error) = self.request_private_chat_host(
                                index,
                                ChatHostWireCommand::Candidate {
                                    action: CandidateAction::CancelMerge,
                                    merge_manager_socket: None,
                                    request: CandidateRequest::Ordinary,
                                    repair_operation: None,
                                },
                            ) {
                                let _ = diagnostic_line(format!("mutator_queued_merge_host_clear_unsent chat={chat} reason={}\n", serde_json::to_string(&format!("{error:#}")).unwrap_or_default()));
                            }
                        }
                    }
                    self.request_workspace_cleanup_snapshot();
                }
                (ManagerAction::Stop { .. }, Ok(())) => {
                    let _ =
                        diagnostic_line("mutator_merge_manager_validation_stopped\n".to_owned());
                }
                (ManagerAction::Accept { .. }, Ok(()))
                | (ManagerAction::ApproveDependency { .. }, Ok(()))
                | (ManagerAction::DeclineDependency { .. }, Ok(())) => {}
                (action, Err(error)) => {
                    let detail = format!("{error:#}");
                    self.notice = Some(Notice::navigation(
                        match action {
                            ManagerAction::Cancel { .. }
                                if detail.contains("no longer be withdrawn") =>
                            {
                                "notice.manager_already_started"
                            }
                            ManagerAction::Cancel { .. } => "notice.manager_cancel_failed",
                            ManagerAction::Accept { .. } => "notice.manager_accept_failed",
                            ManagerAction::Stop { .. } => "notice.manager_stop_failed",
                            ManagerAction::ApproveDependency { .. } => {
                                "notice.manager_dependency_approve_failed"
                            }
                            ManagerAction::DeclineDependency { .. } => {
                                "notice.manager_dependency_decline_failed"
                            }
                        },
                        &[],
                        if matches!(action, ManagerAction::Cancel { .. })
                            && detail.contains("no longer be withdrawn")
                        {
                            None
                        } else {
                            Some(detail.clone())
                        },
                    ));
                }
            }
            self.frames.invalidate();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::{test_budget, TEST_LOADED_PROCESS_DEADLINE};
    use std::sync::Mutex;

    #[test]
    fn manager_worker_keeps_exact_targets_bounds_admission_and_drains_after_close() {
        let (ping, _) = make_ping().unwrap();
        let (seen, observations) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let first = true;
        // The production worker uses Fn. A mutex holds this one-shot fixture.
        let gate = Mutex::new((first, wait));
        let mut worker = ManagerOperations::with_executor(ping, move |request| {
            seen.send((request.serial, request.action.clone())).unwrap();
            let mut gate = gate.lock().unwrap();
            if gate.0 {
                gate.0 = false;
                gate.1.recv().unwrap();
            }
            Ok(())
        })
        .unwrap();
        let action = ManagerAction::Cancel {
            chat: "original chat".to_owned(),
            proposal: "original proposal".to_owned(),
        };
        worker.admit(PathBuf::new(), action.clone()).unwrap();
        let (_, observed) = observations
            .recv_timeout(test_budget(TEST_LOADED_PROCESS_DEADLINE))
            .unwrap();
        assert_eq!(observed, action);
        worker.admit(PathBuf::new(), action.clone()).unwrap();
        assert_eq!(worker.pending.len(), 1);
        for attempt in 1..CAPACITY {
            worker
                .admit(
                    PathBuf::new(),
                    ManagerAction::Stop {
                        oid: "original commit".to_owned(),
                        attempt: attempt as u32,
                    },
                )
                .unwrap();
        }
        assert!(worker
            .admit(
                PathBuf::new(),
                ManagerAction::Accept {
                    operation: "overflow".to_owned(),
                    digest: "digest".to_owned()
                }
            )
            .unwrap_err()
            .to_string()
            .contains("busy"));
        let (closed, closed_window) = mpsc::channel();
        let closing = thread::spawn(move || {
            drop(worker);
            closed.send(()).unwrap();
        });
        release.send(()).unwrap();
        closed_window
            .recv_timeout(test_budget(TEST_LOADED_PROCESS_DEADLINE))
            .unwrap();
        closing.join().unwrap();
        for attempt in 1..CAPACITY {
            let (_, action) = observations.try_recv().unwrap();
            assert_eq!(
                action,
                ManagerAction::Stop {
                    oid: "original commit".to_owned(),
                    attempt: attempt as u32
                }
            );
        }
    }

    #[test]
    fn manager_press_keeps_the_attempt_the_window_drew() {
        seeddesk_test_seal::seal_test!();
        let mut window = crate::frontend::headless::HeadlessMutator::open();
        let snapshot = |attempt| {
            Arc::new(crate::tests_prelude::test_manager_snapshot(
                ManagerPhase::Validating {
                    oid: "a".repeat(40),
                    attempt,
                    started_unix_ms: 0,
                    output_path: PathBuf::new(),
                    failures_since_merge: 0,
                },
            ))
        };
        window.mutator.merge_manager_model.snapshot = Some(snapshot(1));
        window.mutator.record_drawn_manager_actions();
        // A feed can advance the model before the next rendered frame.
        window.mutator.merge_manager_model.snapshot = Some(snapshot(2));
        let drawn = window
            .mutator
            .drawn_manager_action(ClickTarget::StopManagerValidation);
        assert_eq!(
            drawn,
            Some(ManagerAction::Stop {
                oid: "a".repeat(40),
                attempt: 1
            })
        );
        let (sender, requests) = mpsc::sync_channel(CAPACITY);
        let (_, receiver) = mpsc::channel();
        window.mutator.workers.manager_operations = ManagerOperations {
            sender: Some(sender),
            worker: None,
            receiver,
            pending: BTreeMap::new(),
            next_serial: 0,
            pressed: Some((ClickTarget::StopManagerValidation, drawn)),
            drawn: Default::default(),
        };
        window.mutator.merge_manager.socket_path = Some(PathBuf::from("manager.sock"));
        window
            .mutator
            .queue_manager_action(ClickTarget::StopManagerValidation);
        assert_eq!(
            requests.try_recv().unwrap().action,
            ManagerAction::Stop {
                oid: "a".repeat(40),
                attempt: 1
            }
        );
    }

    #[test]
    fn stale_manager_answers_do_not_complete_a_newer_serial() {
        let (sender, _) = mpsc::sync_channel(CAPACITY);
        let (results, receiver) = mpsc::channel();
        let action = ManagerAction::Accept {
            operation: "repair".to_owned(),
            digest: "exact digest".to_owned(),
        };
        let mut worker = ManagerOperations {
            sender: Some(sender),
            worker: None,
            receiver,
            pending: BTreeMap::from([(action.clone(), 2)]),
            next_serial: 2,
            pressed: None,
            drawn: Default::default(),
        };
        results
            .send(Outcome {
                serial: 1,
                action: action.clone(),
                result: Err(anyhow::anyhow!("stale failure")),
            })
            .unwrap();
        assert!(worker.next_current().is_none());
        assert_eq!(worker.pending[&action], 2);
        results
            .send(Outcome {
                serial: 2,
                action: action.clone(),
                result: Ok(()),
            })
            .unwrap();
        assert!(worker.next_current().unwrap().result.is_ok());
        assert!(!worker.pending.contains_key(&action));
    }
    #[test]
    fn two_windows_keep_the_exact_audit_digest_and_refuse_the_older_decision() {
        seeddesk_test_seal::seal_test!();
        let snapshot = |digest: &str| {
            Arc::new(crate::tests_prelude::test_manager_snapshot(
                ManagerPhase::AwaitingUnexpectedRepairDecision {
                    operation_id: "audit-repair".to_owned(),
                    before_oid: "a".repeat(40),
                    repaired_oid: "b".repeat(40),
                    diff_sha256: digest.to_owned(),
                    broker_paths: Vec::new(),
                    acceptance_paths: vec!["supply-chain/audits.toml".to_owned()],
                    patch_path: PathBuf::new(),
                    validation_output_path: None,
                },
            ))
        };
        let current = "d".repeat(64);
        for digest in ["c".repeat(64), current.clone()] {
            let mut window = crate::frontend::headless::HeadlessMutator::open();
            window
                .mutator
                .merge_manager_model
                .apply_snapshot(&snapshot(&digest));
            window.mutator.record_drawn_manager_actions();
            let drawn = window
                .mutator
                .drawn_manager_action(ClickTarget::AcceptUnexpectedRepair);
            window
                .mutator
                .merge_manager_model
                .apply_snapshot(&snapshot(&current));
            let (sender, requests) = mpsc::sync_channel(CAPACITY);
            let (results, receiver) = mpsc::channel();
            window.mutator.workers.manager_operations = ManagerOperations {
                sender: Some(sender),
                worker: None,
                receiver,
                pending: BTreeMap::new(),
                next_serial: 0,
                pressed: Some((ClickTarget::AcceptUnexpectedRepair, drawn)),
                drawn: Default::default(),
            };
            window.mutator.merge_manager.socket_path = Some(PathBuf::from("fixture.sock"));
            window
                .mutator
                .queue_manager_action(ClickTarget::AcceptUnexpectedRepair);
            let request = requests.try_recv().unwrap();
            assert_eq!(
                request.action,
                ManagerAction::Accept {
                    operation: "audit-repair".to_owned(),
                    digest: digest.clone()
                }
            );
            results
                .send(Outcome {
                    serial: request.serial,
                    action: request.action,
                    result: if digest == current {
                        Ok(())
                    } else {
                        Err(anyhow::anyhow!(
                            "unexpected repair no longer matches the requested operation and diff"
                        ))
                    },
                })
                .unwrap();
            window.mutator.poll_manager_operations();
            if digest != current {
                assert!(window
                    .mutator
                    .notice
                    .as_deref()
                    .unwrap()
                    .contains("no longer matches"));
            } else {
                assert!(window.mutator.notice.is_none());
            }
        }
    }
}
