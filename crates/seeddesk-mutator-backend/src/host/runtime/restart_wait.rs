//! Persist, answer, reap and resume a wait for the running session to contain
//! a fix. The provider is reaped once the turn that asked is over.

use super::{gate_wait::GateWaitWaker, ChatHostRuntime};
use crate::events::mpsc::SyncSender;
use crate::restart_wait::{
    self, DurableRestartWait, RestartParkRequest, RestartWake, RunningSession,
};
use crate::vm_bridge::{VmPortalOutcome, VmPortalReply};
use anyhow::{ensure, Context, Result};
use serde_json::json;
use std::time::{Duration, Instant};

/// How far ahead a timed park's deadline timer is armed at most.
const TIMED_PARK_RECHECK: Duration = Duration::from_secs(15 * 60);

pub struct RestartWait {
    pub durable: DurableRestartWait,
    /// The request, until the wait is saved and the request answered.
    reply: Option<SyncSender<VmPortalReply>>,
    /// The moment the turn that asked is reaped by, while it still has its
    /// provider after the request was answered.
    pub(super) finish_by: Option<Instant>,
    pub(super) reaped: bool,
    pub(super) next_check: Instant,
}

impl RestartWait {
    pub fn recovered(durable: DurableRestartWait) -> Self {
        Self {
            durable,
            reply: None,
            finish_by: None,
            reaped: true,
            next_check: seeddesk_core::clock::behaviour(),
        }
    }

    /// Whether the agent is parked on this wait: its provider is gone, not
    /// still writing the answer it ends its turn with.
    pub fn parked(&self) -> bool {
        self.reaped
    }
}

impl ChatHostRuntime {
    fn restart_parks(&self) -> Option<std::sync::Arc<restart_wait::RestartParks>> {
        self.host
            .session
            .build_broker
            .vm_gateway()
            .restart_parks
            .clone()
    }

    pub fn refuse_restart_park_requests(&self, reason: &str) {
        if let Some(parks) = self.restart_parks() {
            for _ in 0..2 {
                let Some(request) = parks.take() else { break };
                let _ = request
                    .reply
                    .try_send(restart_wait::refused_by(request.tool(), reason));
            }
        }
    }

    /// Recomputed from wall time and capped at TIMED_PARK_RECHECK so suspend or clock steps do not
    /// delay wakes.
    pub(super) fn timed_park_deadline(&self) -> Option<Instant> {
        let wait = self.suspension.restart()?;
        let timer = wait.durable.timer.as_ref()?;
        if !wait.reaped || wait.durable.woke.is_some() {
            return None;
        }
        let remaining = Duration::from_millis(
            timer
                .deadline_unix_ms
                .saturating_sub(seeddesk_core::clock::wall_unix_millis()),
        );
        Some(seeddesk_core::clock::behaviour() + remaining.min(TIMED_PARK_RECHECK))
    }

    pub(super) fn restart_performance_directory(&self) -> Result<std::path::PathBuf> {
        #[cfg(any(test, feature = "test-support"))]
        if std::env::var_os(crate::hosted_hooks::HOSTED_CHAT_HOST).is_some() {
            if let Some(path) = std::env::var_os("SEEDDESK_PERFORMANCE") {
                return Ok(path.into());
            }
        }
        seeddesk_core::runtime_trust::performance_directory()
    }

    /// Only a performance record of this host's own launch supplies session
    /// facts. A retained snapshot from an older session proves nothing.
    fn running_restart_session(&self, commit: Option<&str>) -> Result<RunningSession> {
        let session = crate::current_seeddesk_session()
            .context("This host cannot identify its SeedDesk session.")?;
        let mut running = RunningSession {
            session,
            host_commit: crate::gate::build_id_commit(seeddesk_core::build_identity::build_id())
                .map(str::to_owned),
            ..Default::default()
        };
        let directory = self.restart_performance_directory()?;
        // A record not yet published, or being repaired, cannot prove a restart;
        // it also must not prevent the person ending this wait early.
        if let Some(record) = crate::gate::read_performance_record_identity(&directory)
            .ok()
            .flatten()
        {
            if record.run_id.as_deref() == Some(running.session.as_str()) {
                running.seeddesk_commit =
                    crate::gate::build_id_commit(&record.broker_build_id).map(str::to_owned);
                running.started_unix_seconds = record
                    .session_uptime_seconds
                    .filter(|uptime| {
                        uptime.is_finite()
                            && *uptime >= 0.0
                            && *uptime <= record.captured_unix_seconds as f64
                    })
                    .map(|uptime| (record.captured_unix_seconds as f64 - uptime).round() as u64);
            }
        }
        // First performance snapshot can take a minute; probe_broker_identity proves commit
        // inclusion immediately (without session start time), while finishing a saved wait requires
        // the full snapshot.
        if commit.is_some() && running.seeddesk_commit.is_none() {
            running.seeddesk_commit = crate::gate::probe_broker_identity()
                .ok()
                .and_then(|build| crate::gate::build_id_commit(&build).map(str::to_owned));
        }
        if let (Some(requested), Some(broker), Some(host)) = (
            commit,
            running.seeddesk_commit.as_deref(),
            running.host_commit.as_deref(),
        ) {
            // These identities never change inside a session's host, so the
            // recorded answer is reused while waiting for another launch.
            if let Some(previous) = self
                .suspension
                .restart()
                .map(|wait| &wait.durable.running)
                .filter(|previous| {
                    previous.session == running.session
                        && previous.seeddesk_commit == running.seeddesk_commit
                        && previous.host_commit == running.host_commit
                })
            {
                running.includes_requested_commit = previous.includes_requested_commit;
            }
            if running.includes_requested_commit.is_none() {
                let repository = &self.host.session.workspace.canonical_root;
                let contains = |source: &str| -> Result<bool> {
                    if crate::existing_commit(repository, source)?.is_none() {
                        return Ok(false);
                    }
                    crate::checkout_git_status(
                        repository,
                        &["merge-base", "--is-ancestor", requested, source],
                        "check the running build's ancestry",
                    )
                };
                running.includes_requested_commit = Some(contains(broker)? && contains(host)?);
            }
        }
        Ok(running)
    }

    fn admit_restart_park(&self, request: &RestartParkRequest) -> Result<()> {
        ensure!(
            self.requesting_turn_is_running(),
            "The turn that asked is no longer running."
        );
        ensure!(!self.provider_parked(), super::parked_turn::ALREADY_PARKED);
        ensure!(!self.host.session.build_broker.build_in_progress(),
            "This chat's own gate or diagnostic is still running. Park on it with inspect_gate and park true, then call {} once it has ended.", request.tool());
        if let Some(refusal) = self.background_subagents_refuse_parking() {
            anyhow::bail!(refusal);
        }
        ensure!(
            self.suspension.pending_landing().is_none()
                && self.pending_prepared_chat.is_none()
                && self.pending_diagnostic.is_none()
                && self.pending_soak.is_none(),
            "Finish other agent work and pending requests before parking."
        );
        if let Some(commit) = &request.commit {
            let repository = &self.host.session.workspace.canonical_root;
            ensure!(
                crate::existing_commit(repository, commit)?.as_deref() == Some(commit.as_str()),
                "The requested commit is unknown to this repository."
            );
            ensure!(
                crate::checkout_git_status(
                    repository,
                    &["merge-base", "--is-ancestor", commit, "HEAD"],
                    "check the requested canonical commit"
                )?,
                "The requested commit is not reachable from canonical. Wait for its landing first."
            );
        }
        Ok(())
    }

    pub fn poll_restart_wait(&mut self) {
        if let Err(error) = self.advance_restart_wait() {
            let detail = format!("Could not keep the wait for a SeedDesk restart: {error:#}");
            self.report_suspension_problem(detail);
        }
    }

    fn advance_restart_wait(&mut self) -> Result<()> {
        if let Some(parks) = self.restart_parks() {
            for _ in 0..2 {
                let Some(request) = parks.take() else { break };
                let running = self.admit_restart_park(&request).and_then(|()| {
                    if request.timer.is_some() {
                        // A timed park needs no session facts; it names the
                        // session it began in only as evidence.
                        Ok(RunningSession {
                            session: crate::current_seeddesk_session()
                                .unwrap_or_else(|| "unknown".to_owned()),
                            ..Default::default()
                        })
                    } else {
                        self.running_restart_session(request.commit.as_deref())
                    }
                });
                let running = match running {
                    Ok(running) => running,
                    Err(error) => {
                        let _ = request.reply.try_send(restart_wait::refused_by(
                            request.tool(),
                            format!("{error:#}"),
                        ));
                        continue;
                    }
                };
                if request.commit.is_some() && running.includes_requested_commit == Some(true) {
                    let _ = request.reply.try_send(VmPortalReply::new(VmPortalOutcome::Ok,
                        format!("Nothing was parked: the running SeedDesk and Mutator chat host already contain the requested commit.\n{}", running.text(request.commit.as_deref())),
                        json!({"tool": restart_wait::TOOL_NAME, "parked": false, "running": running})));
                    continue;
                }
                // Hold this request until everything before it is durable.
                self.suspension.set_restart(Some(RestartWait {
                    durable: DurableRestartWait {
                        id: uuid::Uuid::new_v4().simple().to_string(),
                        model: self
                            .host
                            .session
                            .runner
                            .as_ref()
                            .context("no requesting provider")?
                            .identity
                            .model,
                        called_session: running.session.clone(),
                        commit: request.commit,
                        running,
                        woke: None,
                        timer: request.timer.map(crate::timed_park::Timer::starting_now),
                    },
                    reply: Some(request.reply),
                    finish_by: None,
                    reaped: false,
                    next_check: seeddesk_core::clock::behaviour(),
                }))?;
            }
        }
        let Some(wait) = self.suspension.restart() else {
            return Ok(());
        };
        if !wait.reaped {
            if wait.reply.is_some() {
                if !self.conversation_is_saved()? {
                    return Ok(());
                }
                if !self
                    .host
                    .session
                    .build_broker
                    .begin_parked_turn_without_build()
                {
                    let wait = self.suspension.restart_mut().unwrap();
                    let tool = if wait.durable.timer.is_some() {
                        crate::timed_park::TOOL_NAME
                    } else {
                        restart_wait::TOOL_NAME
                    };
                    if let Some(reply) = wait.reply.take() {
                        let _ = reply.try_send(restart_wait::refused_by(
                            tool,
                            format!(
                                "This chat's own gate or diagnostic is still running. Park on it with inspect_gate and park true, then call {tool} once it has ended."
                            ),
                        ));
                    }
                    self.suspension.set_restart(None)?;
                    self.revision = self.revision.wrapping_add(1).max(1);
                    return Ok(());
                }
                let durable = self.suspension.restart().unwrap().durable.clone();
                self.persist_restart_wait(&durable)?;
                // Reply while the requesting turn still runs so the agent reads it is parked and
                // ends its turn; the restart notice follows once the provider is reaped.
                self.arm_parked_turn(&durable.id);
                let wait = self.suspension.restart_mut().unwrap();
                if let Some(reply) = wait.reply.take() {
                    let _ = reply.try_send(match &wait.durable.timer {
                        Some(timer) => VmPortalReply::new(VmPortalOutcome::Ok,
                            format!("Parked for {} until {}. Mutator resumes you then, earlier when someone writes to this chat. {}",
                                crate::timed_park::duration_text(timer.minutes),
                                crate::manager::send_time_label(timer.deadline_unix_ms),
                                super::parked_turn::FINISH_THE_TURN),
                            json!({"tool": crate::timed_park::TOOL_NAME, "parked": true,
                                "deadline": crate::manager::send_time_label(timer.deadline_unix_ms)})),
                        None => VmPortalReply::new(VmPortalOutcome::Ok,
                            format!("Parked. Mutator resumes you once SeedDesk has restarted onto the build this wait needs, earlier when someone writes to this chat. {}", super::parked_turn::FINISH_THE_TURN),
                            json!({"tool": restart_wait::TOOL_NAME, "parked": true})),
                    });
                }
                wait.finish_by = Some(super::parked_turn::finish_deadline());
                self.revision = self.revision.wrapping_add(1).max(1);
            }
            let (wait_id, finish_by) = {
                let wait = self.suspension.restart().unwrap();
                (wait.durable.id.clone(), wait.finish_by)
            };
            self.poll_parked_turn_yield(&wait_id);
            if !self.parked_turn_is_over(finish_by) || !self.stop_portal_requester()? {
                return Ok(());
            }
            self.clear_parked_turn();
            let wait = self.suspension.restart_mut().unwrap();
            wait.reaped = true;
            wait.finish_by = None;
            let durable = wait.durable.clone();
            self.show_gate_wait_notice(
                format!("{}{}", restart_wait::NOTICE_PREFIX, durable.id),
                restart_wait::notice(&durable),
            );
            self.revision = self.revision.wrapping_add(1).max(1);
        }
        let wait = self.suspension.restart().unwrap();
        if wait.durable.timer.is_some() {
            let now = seeddesk_core::clock::wall_unix_millis();
            if wait.durable.woke.is_none() && wait.durable.satisfied(now) {
                let wait = self.suspension.restart_mut().unwrap();
                wait.durable.woke = Some(RestartWake::TimeUp);
                if let Some(timer) = &mut wait.durable.timer {
                    timer.ended_unix_ms = Some(now);
                }
            }
        } else if wait.durable.woke.is_none()
            && seeddesk_core::clock::behaviour() >= wait.next_check
        {
            let running = self.running_restart_session(wait.durable.commit.as_deref())?;
            let wait = self.suspension.restart_mut().unwrap();
            wait.next_check = seeddesk_core::clock::behaviour() + Duration::from_secs(5);
            wait.durable.running = running;
            if wait
                .durable
                .satisfied(seeddesk_core::clock::wall_unix_millis())
            {
                wait.durable.woke = Some(RestartWake::Restarted);
            }
        }
        if self
            .suspension
            .restart()
            .is_some_and(|wait| wait.durable.woke.is_some())
        {
            self.finish_restart_wait()?;
        }
        Ok(())
    }

    fn finish_restart_wait(&mut self) -> Result<()> {
        let durable = self
            .suspension
            .restart()
            .context("no restart wait")?
            .durable
            .clone();
        self.persist_restart_wait(&durable)?;
        self.retire_restart_notice();
        self.queue_trusted_portal_continuation(
            durable.model,
            &format!("{}{}", restart_wait::RESUME_PREFIX, durable.id),
            &restart_wait::continuation(&durable),
            "SeedDesk restart wait",
        )?;
        self.retire_suspension(crate::WaitKind::Restart, &durable.id)?;
        self.core
            .apply_and_record(crate::TranscriptRecord::NoticeUpdate {
                item: format!("{}{}", restart_wait::NOTICE_PREFIX, durable.id),
                text: if durable.timer.is_some() {
                    "The agent is resuming after its timed wait."
                } else {
                    "The agent is resuming after its wait for a SeedDesk restart."
                }
                .to_owned(),
            });
        self.suspension.set_restart(None)?;
        match durable.woke {
            Some(RestartWake::Restarted) => {
                self.note_result_resume(crate::host::wake::WakeCause::RestartResult, "restart");
            }
            Some(RestartWake::TimeUp) => {
                self.note_result_resume(crate::host::wake::WakeCause::TimerResult, "timer");
            }
            _ => {}
        }
        self.provider_queue_recovery_needed = true;
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(())
    }

    /// End a wait for a SeedDesk restart early for a message written to the
    /// agent, leaving its resume queued for the provider
    /// [`Self::wake_suspension_for_input`] starts.
    pub fn end_restart_wait_for_input(&mut self, writer: GateWaitWaker) -> Result<()> {
        let Some(wait) = self.suspension.restart() else {
            return Ok(());
        };
        ensure!(
            wait.reaped,
            crate::host::wake::DeliveryDeferral::ProviderParking
        );
        if wait.durable.woke.is_none() {
            let wait = if wait.durable.timer.is_some() {
                let wait = self.suspension.restart_mut().unwrap();
                if let Some(timer) = &mut wait.durable.timer {
                    timer.ended_unix_ms = Some(seeddesk_core::clock::wall_unix_millis());
                }
                wait
            } else {
                let running = self.running_restart_session(wait.durable.commit.as_deref())?;
                let wait = self.suspension.restart_mut().unwrap();
                wait.durable.running = running;
                wait
            };
            wait.durable.woke = Some(match writer {
                GateWaitWaker::Person => RestartWake::Person,
                GateWaitWaker::Mutator => RestartWake::Mutator,
            });
        }
        self.finish_restart_wait()
    }

    pub fn abandon_restart_wait(&mut self) -> Result<()> {
        self.clear_parked_turn();
        if let Some(wait) = self.suspension.restart_mut() {
            let durable = wait.durable.clone();
            if let Some(reply) = wait.reply.take() {
                let tool = if durable.timer.is_some() {
                    crate::timed_park::TOOL_NAME
                } else {
                    restart_wait::TOOL_NAME
                };
                let _ = reply.try_send(restart_wait::refused_by(
                    tool,
                    "The person stopped this chat.",
                ));
            }
            self.retire_suspension(crate::WaitKind::Restart, &durable.id)?;
            self.core
                .apply_and_record(crate::TranscriptRecord::NoticeUpdate {
                    item: format!("{}{}", restart_wait::NOTICE_PREFIX, durable.id),
                    text: if durable.timer.is_some() {
                        "The timed wait was stopped."
                    } else {
                        "The wait for a SeedDesk restart was stopped."
                    }
                    .to_owned(),
                });
            self.suspension.set_restart(None)?;
            self.revision = self.revision.wrapping_add(1).max(1);
        }
        Ok(())
    }
}
