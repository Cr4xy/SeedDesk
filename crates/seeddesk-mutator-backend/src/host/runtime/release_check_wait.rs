//! Manages Release Gate wait lifecycle. Unsettled runs are watched without CPU spin via inotify on
//! run.json (seeddesk_wait::Paths) and pidfd on live supervisors (seeddesk_wait::Process).

use super::{gate_wait::GateWaitWaker, ChatHostRuntime};
use crate::events::mpsc::SyncSender;
use crate::landing_wait::WakeOn;
use crate::release_check_wait::{
    self, DurableReleaseCheckWait, ObservedRunState, ReleaseCheckParkRequest, ReleaseCheckWaitWire,
    ReleaseCheckWake, RunOutcomeDetail, WatchedReleaseCheck,
};
use crate::release_checks::{self, Run, RunState};
use crate::vm_bridge::{VmPortalOutcome, VmPortalReply};
use anyhow::{bail, ensure, Context, Result};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::os::fd::{AsFd, BorrowedFd};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Fallback recheck interval used only if a live supervisor PID could not be
/// pinned via `pidfd_open`. Normal watching uses inotify + pidfd with no timer.
const SUPERVISOR_FALLBACK_RECHECK: Duration = Duration::from_secs(5);

pub struct ReleaseCheckWait {
    pub durable: DurableReleaseCheckWait,
    /// The request, until the wait is saved and answered.
    reply: Option<SyncSender<VmPortalReply>>,
    /// The moment the turn that asked is reaped by, while it still has its
    /// provider after the request was answered.
    pub(super) finish_by: Option<Instant>,
    pub(super) reaped: bool,
    supervisors: BTreeMap<String, (i32, seeddesk_wait::Process)>,
    /// Armed only if a live supervisor could not be pinned via pidfd.
    fallback_check: Option<Instant>,
}

impl ReleaseCheckWait {
    pub fn recovered(durable: DurableReleaseCheckWait) -> Self {
        Self {
            durable,
            reply: None,
            finish_by: None,
            reaped: true,
            supervisors: BTreeMap::new(),
            fallback_check: None,
        }
    }

    pub fn parked(&self) -> bool {
        self.reaped
    }
}

impl ChatHostRuntime {
    pub(super) fn release_checks_home(&self) -> PathBuf {
        self.host
            .session
            .ownership
            .store
            .shared_state_directory
            .join(release_checks::HOME_DIRECTORY)
    }

    fn release_check_parks(&self) -> Option<std::sync::Arc<release_check_wait::ReleaseCheckParks>> {
        self.host
            .session
            .build_broker
            .vm_gateway()
            .release_check_parks
            .clone()
    }

    pub fn refuse_release_check_park_requests(&self, reason: &str) {
        if let Some(parks) = self.release_check_parks() {
            for _ in 0..2 {
                let Some(request) = parks.take() else { break };
                let _ = request.reply.try_send(release_check_wait::refused(reason));
            }
        }
    }

    pub fn release_check_wait_wire(&self) -> Option<ReleaseCheckWaitWire> {
        self.suspension
            .release_check()
            .filter(|wait| wait.parked())
            .map(|wait| wait.durable.wire())
    }

    pub(in crate::host::runtime) fn release_check_watch_paths(&self) -> Vec<PathBuf> {
        let Some(wait) = self.suspension.release_check() else {
            return Vec::new();
        };
        if wait.durable.woke.is_some() {
            return Vec::new();
        }
        let home = self.release_checks_home();
        wait.durable
            .runs
            .iter()
            .filter(|run| !run.state.settled())
            .map(|run| release_checks::run_record_path(&home, &run.run_id))
            .collect()
    }

    pub(in crate::host::runtime) fn release_check_supervisor_fds(&self) -> Vec<BorrowedFd<'_>> {
        let Some(wait) = self.suspension.release_check() else {
            return Vec::new();
        };
        if !wait.reaped || wait.durable.woke.is_some() {
            return Vec::new();
        }
        wait.supervisors
            .values()
            .map(|(_, process)| process.as_fd())
            .collect()
    }

    pub(super) fn release_check_fallback_deadline(&self) -> Option<Instant> {
        let wait = self.suspension.release_check()?;
        if !wait.reaped || wait.durable.woke.is_some() {
            return None;
        }
        wait.fallback_check
    }

    fn admit_release_check_park(&self) -> Result<()> {
        ensure!(
            self.requesting_turn_is_running(),
            "The turn that asked is no longer running."
        );
        ensure!(!self.provider_parked(), super::parked_turn::ALREADY_PARKED);
        ensure!(
            !self.host.session.build_broker.build_in_progress(),
            "This chat's own gate or diagnostic is still running. Park on it with inspect_gate and park true, then call {} once it has ended.",
            release_check_wait::TOOL_NAME
        );
        if let Some(refusal) = self.background_subagents_refuse_parking() {
            bail!(refusal);
        }
        ensure!(
            self.suspension.pending_landing().is_none()
                && self.pending_prepared_chat.is_none()
                && self.pending_diagnostic.is_none()
                && self.pending_soak.is_none(),
            "Finish other agent work and pending requests before parking."
        );
        Ok(())
    }

    fn resolve_release_check_targets(
        &self,
        targets: &[String],
    ) -> Result<Vec<(WatchedReleaseCheck, Option<Run>)>> {
        let home = self.release_checks_home();
        let declared_checks =
            release_checks::read_checks_for_project(&self.host.session.workspace.canonical_root)
                .ok();
        let check_name_of = |check_id: &str, live: &Run| -> Option<String> {
            declared_checks
                .as_ref()
                .and_then(|checks| checks.iter().find(|check| check.id == check_id))
                .map(|check| check.name("en").to_owned())
                .or_else(|| live.name.clone())
        };

        let mut all_runs: Option<Vec<Run>> = None;
        let mut seen = BTreeSet::new();
        let mut resolved = Vec::with_capacity(targets.len());

        for target in targets {
            if release_checks::valid_run_id(target) {
                let mut run = release_checks::read_run(&home, target)?
                    .with_context(|| format!("No Release Gate run {target} exists."))?;
                release_checks::reconcile_run(&home, &mut run);
                if seen.insert(run.run_id.clone()) {
                    let name = check_name_of(&run.check, &run);
                    resolved.push((WatchedReleaseCheck::from_run(&run, name), Some(run)));
                }
            } else if release_checks::valid_check_id(target) {
                if all_runs.is_none() {
                    let mut runs = release_checks::read_runs(&home)?;
                    for run in &mut runs {
                        if run.state == RunState::Running {
                            release_checks::reconcile_run(&home, run);
                        }
                    }
                    all_runs = Some(runs);
                }
                let runs = all_runs.as_deref().unwrap_or(&[]);
                let declared = declared_checks
                    .as_ref()
                    .is_some_and(|checks| checks.iter().any(|check| check.id == *target));
                let has_any_run = runs.iter().any(|run| run.check == *target);
                ensure!(
                    declared || has_any_run,
                    "Unknown Release Gate check {target}."
                );
                let active = runs
                    .iter()
                    .find(|run| run.check == *target && run.state == RunState::Running);
                let Some(active) = active else {
                    if let Some(latest) = runs.iter().find(|run| run.check == *target) {
                        bail!(
                            "Release Gate check {target} has no currently running run (latest run {} is {}). Pass an exact run_id to read a finished run.",
                            latest.run_id,
                            latest.state.as_str()
                        );
                    }
                    bail!("Release Gate check {target} has no currently running run.");
                };
                if seen.insert(active.run_id.clone()) {
                    let name = check_name_of(&active.check, active);
                    resolved.push((
                        WatchedReleaseCheck::from_run(active, name),
                        Some(active.clone()),
                    ));
                }
            } else {
                bail!("{target:?} is neither a valid Release Gate run_id nor a valid check ID.");
            }
        }
        ensure!(!resolved.is_empty(), "Name at least one Release Gate run.");
        Ok(resolved)
    }

    pub fn poll_release_check_wait(&mut self) {
        if let Err(error) = self.advance_release_check_wait() {
            let detail = format!("Could not keep the Release Gate wait: {error:#}");
            self.report_suspension_problem(detail);
        }
    }

    fn advance_release_check_wait(&mut self) -> Result<()> {
        if let Some(parks) = self.release_check_parks() {
            for _ in 0..2 {
                let Some(request) = parks.take() else { break };
                self.handle_release_check_park_request(request)?;
            }
        }
        let Some(wait) = self.suspension.release_check() else {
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
                    let wait = self.suspension.release_check_mut().unwrap();
                    if let Some(reply) = wait.reply.take() {
                        let _ = reply.try_send(release_check_wait::refused(format!(
                            "This chat's own gate or diagnostic is still running. Park on it with inspect_gate and park true, then call {} once it has ended.",
                            release_check_wait::TOOL_NAME
                        )));
                    }
                    self.suspension.set_release_check(None)?;
                    self.revision = self.revision.wrapping_add(1).max(1);
                    return Ok(());
                }
                let durable = self.suspension.release_check().unwrap().durable.clone();
                self.persist_release_check_wait(&durable)?;
                self.arm_parked_turn(&durable.id);
                let run_ids: Vec<&str> =
                    durable.runs.iter().map(|run| run.run_id.as_str()).collect();
                let wait = self.suspension.release_check_mut().unwrap();
                if let Some(reply) = wait.reply.take() {
                    let message = if durable.runs.len() == 1 {
                        format!(
                            "Parked until Release Gate run {} ({}) finishes. Mutator resumes you when it finishes, or earlier when someone writes to this chat. {}",
                            durable.runs[0].run_id,
                            durable.runs[0].label(),
                            super::parked_turn::FINISH_THE_TURN
                        )
                    } else {
                        let condition = match durable.wake_on {
                            WakeOn::All => {
                                format!("all {} Release Gate runs finish", durable.runs.len())
                            }
                            WakeOn::Any => format!(
                                "the first of {} Release Gate runs finishes",
                                durable.runs.len()
                            ),
                        };
                        format!(
                            "Parked until {condition} ({}). Mutator resumes you then, or earlier when someone writes to this chat. {}",
                            run_ids.join(", "),
                            super::parked_turn::FINISH_THE_TURN
                        )
                    };
                    let _ = reply.try_send(VmPortalReply::new(
                        VmPortalOutcome::Ok,
                        message,
                        json!({
                            "tool": release_check_wait::TOOL_NAME,
                            "parked": true,
                            "wake_on": durable.wake_on,
                            "runs": run_ids,
                        }),
                    ));
                }
                wait.finish_by = Some(super::parked_turn::finish_deadline());
                self.revision = self.revision.wrapping_add(1).max(1);
            }
            let (wait_id, finish_by) = {
                let wait = self.suspension.release_check().unwrap();
                (wait.durable.id.clone(), wait.finish_by)
            };
            self.poll_parked_turn_yield(&wait_id);
            if !self.parked_turn_is_over(finish_by) || !self.stop_portal_requester()? {
                return Ok(());
            }
            self.clear_parked_turn();
            let wait = self.suspension.release_check_mut().unwrap();
            wait.reaped = true;
            wait.finish_by = None;
            let durable = wait.durable.clone();
            self.show_gate_wait_notice(
                format!("{}{}", release_check_wait::NOTICE_PREFIX, durable.id),
                release_check_wait::notice(&durable),
            );
            self.revision = self.revision.wrapping_add(1).max(1);
        }

        if self
            .suspension
            .release_check()
            .is_some_and(|wait| wait.durable.woke.is_none())
        {
            self.refresh_watched_release_checks()?;
        }
        if self
            .suspension
            .release_check()
            .is_some_and(|wait| wait.durable.woke.is_some())
        {
            self.finish_release_check_wait()?;
        }
        Ok(())
    }

    fn handle_release_check_park_request(
        &mut self,
        request: ReleaseCheckParkRequest,
    ) -> Result<()> {
        let resolved = self
            .admit_release_check_park()
            .and_then(|()| self.resolve_release_check_targets(&request.runs));
        let resolved = match resolved {
            Ok(resolved) => resolved,
            Err(error) => {
                let _ = request
                    .reply
                    .try_send(release_check_wait::refused(format!("{error:#}")));
                return Ok(());
            }
        };

        let home = self.release_checks_home();
        let watched: Vec<WatchedReleaseCheck> = resolved
            .iter()
            .map(|(watched, _)| watched.clone())
            .collect();
        let already_settled = match request.wake_on {
            WakeOn::All => watched.iter().all(|run| run.state.settled()),
            WakeOn::Any => watched.iter().any(|run| run.state.settled()),
        };
        if already_settled {
            let details: Vec<RunOutcomeDetail> = resolved
                .iter()
                .map(|(watched, live)| RunOutcomeDetail::build(watched, live.as_ref(), &home))
                .collect();
            let _ = request.reply.try_send(release_check_wait::settled_reply(
                request.wake_on,
                &home,
                &details,
            ));
            return Ok(());
        }

        let model = self
            .host
            .session
            .runner
            .as_ref()
            .context("no requesting provider")?
            .identity
            .model;
        self.suspension.set_release_check(Some(ReleaseCheckWait {
            durable: DurableReleaseCheckWait {
                id: uuid::Uuid::new_v4().simple().to_string(),
                model,
                wake_on: request.wake_on,
                runs: watched,
                started_unix_ms: seeddesk_core::clock::wall_unix_millis(),
                ended_unix_ms: None,
                trigger_run_id: None,
                woke: None,
            },
            reply: Some(request.reply),
            finish_by: None,
            reaped: false,
            supervisors: BTreeMap::new(),
            fallback_check: None,
        }))
    }

    fn refresh_watched_release_checks(&mut self) -> Result<()> {
        let home = self.release_checks_home();
        let mut changed = false;
        let mut first_newly_settled: Option<String> = None;
        let mut need_fallback = false;

        let wait = self
            .suspension
            .release_check_mut()
            .context("no Release Gate wait")?;

        for watched in &mut wait.durable.runs {
            if watched.state.settled() {
                wait.supervisors.remove(&watched.run_id);
                continue;
            }
            // Drop any pidfd whose process has already exited so poll never spins.
            if let Some((_, process)) = wait.supervisors.get(&watched.run_id) {
                if process.ended().unwrap_or(true) {
                    wait.supervisors.remove(&watched.run_id);
                }
            }
            let record = release_checks::read_run(&home, &watched.run_id)?;
            match record {
                Some(mut run) => {
                    release_checks::reconcile_run(&home, &mut run);
                    let next_state = ObservedRunState::from(run.state);
                    let next_detail = run.detail.as_deref().and_then(|raw| {
                        release_check_wait::normalize_line(
                            raw,
                            release_check_wait::MAX_DETAIL_BYTES,
                        )
                    });
                    if watched.state != next_state || watched.detail != next_detail {
                        watched.state = next_state;
                        watched.detail = next_detail;
                        changed = true;
                    }
                    if run.state == RunState::Running {
                        if let Some(pid) = run.supervisor_pid {
                            let already_pinned = wait
                                .supervisors
                                .get(&watched.run_id)
                                .is_some_and(|(pinned_pid, _)| *pinned_pid == pid);
                            if !already_pinned {
                                wait.supervisors.remove(&watched.run_id);
                                match u32::try_from(pid).ok().map(seeddesk_wait::Process::pin) {
                                    Some(Ok(Some(process)))
                                        if release_checks::live_supervisor(pid, &run.check)
                                            && !process.ended().unwrap_or(true) =>
                                    {
                                        wait.supervisors
                                            .insert(watched.run_id.clone(), (pid, process));
                                    }
                                    Some(Ok(_)) | None => {
                                        // The supervisor ended or PID was recycled during pinning;
                                        // re-read and reconcile immediately.
                                        if let Some(mut reread) =
                                            release_checks::read_run(&home, &watched.run_id)?
                                        {
                                            release_checks::reconcile_run(&home, &mut reread);
                                            let reread_state = ObservedRunState::from(reread.state);
                                            let reread_detail =
                                                reread.detail.as_deref().and_then(|raw| {
                                                    release_check_wait::normalize_line(
                                                        raw,
                                                        release_check_wait::MAX_DETAIL_BYTES,
                                                    )
                                                });
                                            if watched.state != reread_state
                                                || watched.detail != reread_detail
                                            {
                                                watched.state = reread_state;
                                                watched.detail = reread_detail;
                                                changed = true;
                                            }
                                            if watched.state.settled()
                                                && first_newly_settled.is_none()
                                            {
                                                first_newly_settled = Some(watched.run_id.clone());
                                            }
                                        } else {
                                            watched.state = ObservedRunState::Missing;
                                            watched.detail = Some(
                                                "The run's run.json is no longer present."
                                                    .to_owned(),
                                            );
                                            changed = true;
                                            if first_newly_settled.is_none() {
                                                first_newly_settled = Some(watched.run_id.clone());
                                            }
                                        }
                                    }
                                    Some(Err(_)) => {
                                        need_fallback = true;
                                    }
                                }
                            }
                        } else {
                            need_fallback = true;
                        }
                    } else {
                        wait.supervisors.remove(&watched.run_id);
                        if first_newly_settled.is_none() {
                            first_newly_settled = Some(watched.run_id.clone());
                        }
                    }
                }
                None => {
                    wait.supervisors.remove(&watched.run_id);
                    watched.state = ObservedRunState::Missing;
                    watched.detail = Some("The run's run.json is no longer present.".to_owned());
                    changed = true;
                    if first_newly_settled.is_none() {
                        first_newly_settled = Some(watched.run_id.clone());
                    }
                }
            }
        }

        wait.fallback_check =
            need_fallback.then(|| seeddesk_core::clock::behaviour() + SUPERVISOR_FALLBACK_RECHECK);

        if wait.durable.satisfied() {
            wait.durable.ended_unix_ms = Some(seeddesk_core::clock::wall_unix_millis());
            wait.durable.trigger_run_id = first_newly_settled.or_else(|| {
                wait.durable
                    .runs
                    .iter()
                    .find(|run| run.state.settled())
                    .map(|run| run.run_id.clone())
            });
            wait.durable.woke = Some(ReleaseCheckWake::Settled);
            wait.supervisors.clear();
            wait.fallback_check = None;
        } else if changed {
            let durable = wait.durable.clone();
            self.persist_release_check_wait(&durable)?;
            self.show_gate_wait_notice(
                format!("{}{}", release_check_wait::NOTICE_PREFIX, durable.id),
                release_check_wait::notice(&durable),
            );
            self.revision = self.revision.wrapping_add(1).max(1);
        }
        Ok(())
    }

    fn collect_run_details(&self, durable: &DurableReleaseCheckWait) -> Vec<RunOutcomeDetail> {
        let home = self.release_checks_home();
        durable
            .runs
            .iter()
            .map(|watched| {
                let live = release_checks::read_run(&home, &watched.run_id)
                    .ok()
                    .flatten();
                RunOutcomeDetail::build(watched, live.as_ref(), &home)
            })
            .collect()
    }

    fn finish_release_check_wait(&mut self) -> Result<()> {
        let durable = self
            .suspension
            .release_check()
            .context("no Release Gate wait")?
            .durable
            .clone();
        self.persist_release_check_wait(&durable)?;
        self.retire_restart_notice();
        let resume_item = format!("{}{}", release_check_wait::RESUME_PREFIX, durable.id);
        let continuation = match self.saved_wait_instruction(&resume_item)? {
            Some(saved) => saved,
            None => {
                let details = self.collect_run_details(&durable);
                release_check_wait::continuation(&durable, &self.release_checks_home(), &details)
            }
        };
        self.queue_trusted_portal_continuation(
            durable.model,
            &resume_item,
            &continuation,
            "Release Gate wait",
        )?;
        self.retire_suspension(crate::WaitKind::ReleaseCheck, &durable.id)?;
        self.core
            .apply_and_record(crate::TranscriptRecord::NoticeUpdate {
                item: format!("{}{}", release_check_wait::NOTICE_PREFIX, durable.id),
                text: "The agent is resuming after its Release Gate wait.".to_owned(),
            });
        self.suspension.set_release_check(None)?;
        if durable.woke == Some(ReleaseCheckWake::Settled) {
            self.note_result_resume(
                crate::host::wake::WakeCause::ReleaseCheckResult,
                "release_check",
            );
        }
        self.provider_queue_recovery_needed = true;
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(())
    }

    /// End a Release Gate wait early for person input or a Mutator interrupt,
    /// leaving its continuation queued for the provider
    /// [`Self::wake_suspension_for_input`] starts.
    pub fn end_release_check_wait_for_input(&mut self, writer: GateWaitWaker) -> Result<()> {
        let Some(wait) = self.suspension.release_check() else {
            return Ok(());
        };
        ensure!(
            wait.reaped,
            crate::host::wake::DeliveryDeferral::ProviderParking
        );
        if wait.durable.woke.is_none() {
            // Best-effort refresh so the early-wake summary reports current
            // run states without blocking input delivery on an I/O hiccup.
            let home = self.release_checks_home();
            let wait = self.suspension.release_check_mut().unwrap();
            for watched in &mut wait.durable.runs {
                if watched.state.settled() {
                    continue;
                }
                match release_checks::read_run(&home, &watched.run_id) {
                    Ok(Some(mut run)) => {
                        release_checks::reconcile_run(&home, &mut run);
                        watched.state = ObservedRunState::from(run.state);
                        watched.detail = run.detail.as_deref().and_then(|raw| {
                            release_check_wait::normalize_line(
                                raw,
                                release_check_wait::MAX_DETAIL_BYTES,
                            )
                        });
                    }
                    Ok(None) => {
                        watched.state = ObservedRunState::Missing;
                        watched.detail =
                            Some("The run's run.json is no longer present.".to_owned());
                    }
                    Err(_) => {}
                }
            }
            wait.durable.ended_unix_ms = Some(seeddesk_core::clock::wall_unix_millis());
            wait.durable.woke = Some(match writer {
                GateWaitWaker::Person => ReleaseCheckWake::Person,
                GateWaitWaker::Mutator => ReleaseCheckWake::Mutator,
            });
            wait.supervisors.clear();
            wait.fallback_check = None;
        }
        self.finish_release_check_wait()
    }

    pub fn abandon_release_check_wait(&mut self) -> Result<()> {
        self.clear_parked_turn();
        if let Some(wait) = self.suspension.release_check_mut() {
            let durable = wait.durable.clone();
            if let Some(reply) = wait.reply.take() {
                let _ =
                    reply.try_send(release_check_wait::refused("The person stopped this chat."));
            }
            self.retire_suspension(crate::WaitKind::ReleaseCheck, &durable.id)?;
            self.core
                .apply_and_record(crate::TranscriptRecord::NoticeUpdate {
                    item: format!("{}{}", release_check_wait::NOTICE_PREFIX, durable.id),
                    text: "The Release Gate wait was stopped.".to_owned(),
                });
            self.suspension.set_release_check(None)?;
            self.revision = self.revision.wrapping_add(1).max(1);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::runtime::test_support::{reap_portal_requester, HostTestRig};
    use crate::host::wake::WakeCause;
    use crate::{ChatStatus, QueuedMessageRecord};
    use std::io::{BufRead, BufReader};
    use std::process::{Child, ChildStdin, Command, Stdio};

    const RUN_A: &str = "20261216T210000Z-all-tests-a1b2c3";
    const COMMIT: &str = "1111111111111111111111111111111111111111";

    struct LiveSupervisor {
        child: Child,
        stdin: Option<ChildStdin>,
    }

    impl LiveSupervisor {
        fn spawn(check: &str) -> Self {
            let mut child = Command::new("python3")
                .args([
                    "-c",
                    "import sys; sys.stdout.write('R\\n'); sys.stdout.flush(); sys.stdin.read()",
                    "release_checks.py",
                    "supervise",
                    "--check",
                    check,
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn test release-check supervisor");
            let stdout = child.stdout.take().unwrap();
            let mut line = String::new();
            BufReader::new(stdout).read_line(&mut line).unwrap();
            assert_eq!(line.trim(), "R");
            let stdin = child.stdin.take();
            Self { child, stdin }
        }

        fn pid(&self) -> i32 {
            i32::try_from(self.child.id()).unwrap()
        }

        fn kill_and_reap(&mut self) {
            self.stdin = None;
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    impl Drop for LiveSupervisor {
        fn drop(&mut self) {
            self.kill_and_reap();
        }
    }

    fn write_run(
        home: &std::path::Path,
        run_id: &str,
        check: &str,
        state: &str,
        supervisor_pid: Option<i32>,
        attempts: serde_json::Value,
    ) {
        let dir = release_checks::run_directory(home, run_id);
        std::fs::create_dir_all(&dir).unwrap();
        let record = json!({
            "schema": 1,
            "run_id": run_id,
            "check": check,
            "name": "All tests",
            "commit": COMMIT,
            "runs": 2,
            "state": state,
            "requested_unix_ms": 1_000,
            "started_unix_ms": 1_000,
            "finished_unix_ms": if state == "running" { serde_json::Value::Null } else { json!(2_000) },
            "supervisor_pid": supervisor_pid,
            "detail": serde_json::Value::Null,
            "attempts": attempts,
        });
        seeddesk_atomic_file::write(
            dir.join(release_checks::RECORD_FILE),
            serde_json::to_vec_pretty(&record).unwrap(),
        )
        .unwrap();
    }

    fn ask_park(runtime: &mut ChatHostRuntime, runs: &[&str], wake_on: WakeOn) -> VmPortalReply {
        let (reply, answer) = crate::events::mpsc::sync_channel(1);
        runtime
            .handle_release_check_park_request(ReleaseCheckParkRequest {
                runs: runs.iter().map(|s| (*s).to_owned()).collect(),
                wake_on,
                reply,
            })
            .unwrap();
        runtime.poll_release_check_wait();
        answer.try_recv().expect("immediate park answer or refusal")
    }

    #[test]
    fn refuses_while_gate_or_background_subagent_is_running_and_allows_shell_task() {
        seeddesk_test_seal::seal_test!();
        let mut rig = HostTestRig::single(2701);
        rig.install_claude_runner(1);
        rig.write_runner_session();
        let home = rig.runtime.release_checks_home();
        let _supervisor = LiveSupervisor::spawn("all-tests");
        write_run(
            &home,
            RUN_A,
            "all-tests",
            "running",
            Some(_supervisor.pid()),
            json!([]),
        );

        rig.runtime.core.status = ChatStatus::Streaming;
        let active = rig.begin_active_build();
        let refused = ask_park(&mut rig.runtime, &[RUN_A], WakeOn::All);
        assert_eq!(refused.outcome, VmPortalOutcome::Refused, "{refused:?}");
        assert!(
            refused.summary.contains("inspect_gate"),
            "{}",
            refused.summary
        );
        assert_eq!(refused.data["parked"], false);
        assert!(rig.runtime.suspension.release_check().is_none());
        drop(active);

        rig.runtime.core.background_tasks = 2;
        rig.runtime.core.background_task_details = vec![
            crate::RetainedBackgroundTask {
                task_id: "sub1".to_owned(),
                task_type: "local_agent".to_owned(),
                description: "Audit Release Gate logs".to_owned(),
                first_observed_unix_ms: 100,
            },
            crate::RetainedBackgroundTask {
                task_id: "sh1".to_owned(),
                task_type: "local_bash".to_owned(),
                description: "tail log".to_owned(),
                first_observed_unix_ms: 100,
            },
        ];
        let refused = ask_park(&mut rig.runtime, &[RUN_A], WakeOn::All);
        assert_eq!(refused.outcome, VmPortalOutcome::Refused, "{refused:?}");
        assert!(
            refused.summary.contains("1 background subagent")
                && refused.summary.contains("Audit Release Gate logs"),
            "{}",
            refused.summary
        );
        assert_eq!(refused.data["parked"], false);
        assert!(rig.runtime.suspension.release_check().is_none());

        rig.runtime.core.background_tasks = 0;
        rig.runtime.core.background_task_details.clear();
        rig.runtime.core.live_subordinate_agents = 1;
        let refused = ask_park(&mut rig.runtime, &[RUN_A], WakeOn::All);
        assert_eq!(refused.outcome, VmPortalOutcome::Refused, "{refused:?}");
        assert!(
            refused.summary.contains("1 background subagent"),
            "{}",
            refused.summary
        );
        rig.runtime.core.live_subordinate_agents = 0;

        rig.runtime.core.background_tasks = 1;
        rig.runtime.core.background_task_details = vec![crate::RetainedBackgroundTask {
            task_id: "sh1".to_owned(),
            task_type: "local_bash".to_owned(),
            description: "tail log".to_owned(),
            first_observed_unix_ms: 100,
        }];
        let parked = ask_park(&mut rig.runtime, &[RUN_A], WakeOn::All);
        assert_eq!(parked.outcome, VmPortalOutcome::Ok, "{parked:?}");
        assert_eq!(parked.data["parked"], true);
        assert_eq!(parked.data["runs"], json!([RUN_A]));

        rig.runtime.core.status = ChatStatus::Ready;
        reap_portal_requester(&mut rig.runtime);
        rig.runtime.poll_release_check_wait();
        assert!(rig.runtime.suspension.release_check().unwrap().parked());
        assert_eq!(
            rig.runtime.release_check_supervisor_fds().len(),
            1,
            "live supervisor pidfd must be pinned once parked"
        );
        assert!(
            rig.runtime.release_check_fallback_deadline().is_none(),
            "event-driven pidfd watching needs no fallback timer"
        );
    }

    #[test]
    fn dead_supervisor_with_failed_attempt_settles_as_failed_and_missing_record_wakes() {
        seeddesk_test_seal::seal_test!();
        let mut rig = HostTestRig::single(2702);
        rig.install_claude_runner(1);
        rig.write_runner_session();
        let home = rig.runtime.release_checks_home();

        // A dead supervisor whose first attempt already failed settles as `failed`
        // immediately on admission without parking.
        write_run(
            &home,
            RUN_A,
            "all-tests",
            "running",
            Some(i32::MAX),
            json!([{
                "number": 1,
                "state": "failed",
                "steps": [{
                    "command": ["make", "test-all-profile"],
                    "exit_code": 1,
                    "log": "run-1-step-1.log",
                    "artifacts": null,
                    "failures": ["tests-mutator-host: FAILED: boom"]
                }]
            }]),
        );
        rig.runtime.core.status = ChatStatus::Streaming;
        let reply = ask_park(&mut rig.runtime, &[RUN_A], WakeOn::All);
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{reply:?}");
        assert_eq!(reply.data["parked"], false);
        assert_eq!(reply.data["already_settled"], true);
        assert_eq!(reply.data["runs"][0]["state"], "failed");
        assert!(reply.summary.contains("state: failed"), "{}", reply.summary);
        assert!(
            reply.summary.contains("tests-mutator-host: FAILED: boom"),
            "{}",
            reply.summary
        );

        // If a pinned run's record disappears while parked, the wait settles
        // cleanly as `missing` instead of hanging forever.
        let run_b = "20261216T210500Z-all-tests-d4e5f6";
        let _supervisor = LiveSupervisor::spawn("all-tests");
        write_run(
            &home,
            run_b,
            "all-tests",
            "running",
            Some(_supervisor.pid()),
            json!([]),
        );
        let parked = ask_park(&mut rig.runtime, &[run_b], WakeOn::All);
        assert_eq!(parked.data["parked"], true);
        rig.runtime.core.status = ChatStatus::Ready;
        reap_portal_requester(&mut rig.runtime);
        rig.runtime.poll_release_check_wait();
        assert!(rig.runtime.suspension.release_check().unwrap().parked());

        std::fs::remove_dir_all(release_checks::run_directory(&home, run_b)).unwrap();
        rig.runtime.poll_release_check_wait();
        assert!(rig.runtime.suspension.release_check().is_none());
        let queued = rig.queued();
        let [QueuedMessageRecord::Instruction { text, .. }] = queued.as_slice() else {
            panic!("expected one continuation instruction, got {queued:?}");
        };
        assert!(text.contains("state: missing"), "{text}");
        assert!(text.contains("run.json is no longer present"), "{text}");
    }

    #[test]
    fn interrupt_message_wakes_release_check_wait_early_with_current_state() {
        seeddesk_test_seal::seal_test!();
        let mut rig = HostTestRig::single(2703);
        rig.install_claude_runner(1);
        rig.write_runner_session();
        let home = rig.runtime.release_checks_home();
        let _supervisor = LiveSupervisor::spawn("all-tests");
        write_run(
            &home,
            RUN_A,
            "all-tests",
            "running",
            Some(_supervisor.pid()),
            json!([]),
        );

        rig.runtime.core.status = ChatStatus::Streaming;
        let parked = ask_park(&mut rig.runtime, &[RUN_A], WakeOn::All);
        assert_eq!(parked.data["parked"], true);
        rig.runtime.core.status = ChatStatus::Ready;
        reap_portal_requester(&mut rig.runtime);
        rig.runtime.poll_release_check_wait();
        assert!(rig.runtime.provider_parked());
        assert_eq!(rig.runtime.parked_wait_kind(), Some("release_check"));

        let ended = rig
            .runtime
            .end_suspension_for_input(WakeCause::ChatMessage)
            .unwrap();
        assert_eq!(ended, Some("release_check"));
        assert!(!rig.runtime.provider_parked());
        assert!(rig
            .store
            .read_release_check_wait(&rig.identity)
            .unwrap()
            .is_none());
        let queued = rig.queued();
        let [QueuedMessageRecord::Instruction { text, .. }] = queued.as_slice() else {
            panic!("expected one continuation instruction, got {queued:?}");
        };
        assert!(
            text.contains("The Mutator wrote to you, which ended the wait early."),
            "{text}"
        );
        assert!(text.contains(RUN_A), "{text}");
        assert!(text.contains("state: running"), "{text}");
    }
}
