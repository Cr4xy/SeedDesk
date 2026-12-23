//! Bounded observations of a coordinator's fleet, never fleet admission limits.

use super::*;
use crate::coordinator_tools::FleetOptions;
use crate::events::mpsc;
use crate::{
    agent_is_running_for_state, chat_status_from_wire, AccountProvider, AccountsStore,
    ChatHostSnapshotWire, ChatHostWirePayload, UsageStore,
};
use seeddesk_workflow::provider_usage::UsageSnapshot;
use serde_json::Value;
#[cfg(test)]
use std::path::Path;

/// Leave time for a host tick and the portal reply before its unchanged wait ends.
pub(super) const FLEET_REPLY_RESERVE: std::time::Duration = std::time::Duration::from_secs(1);
// Share the same 64 KiB across a whole wave. Smaller pages keep more detail.
const FLEET_ROWS_BYTES: usize = 64 * 1024;
pub(super) const MAX_FLEET_ROW_BYTES: usize = 4096;
const MAX_OPEN_QUESTIONS: usize = 8;
/// Enough of a report to recognise it; the delivered report carries the rest.
const MAX_ROW_SUMMARY_BYTES: usize = 240;

/// The same snapshot and provider-account lists the merge manager uses. No
/// provider is polled by this read, and stale/failing readings remain unknown.
fn weekly_remaining(
    model: crate::AgentModel,
    snapshot: Option<&UsageSnapshot>,
    now: u64,
) -> Option<u32> {
    let backend = model.backend()?;
    if let Some(provider) = AccountProvider::of(backend) {
        let accounts = AccountsStore::discover(provider).ok().and_then(|store| {
            seeddesk_workflow::provider_accounts::read_provider_accounts(
                &store.default_home,
                provider.diagnostic_name(),
            )
            .ok()
            .flatten()
        });
        if let Some(accounts) = accounts {
            return accounts.capacity(model, now).weekly_remaining();
        }
    }
    snapshot?
        .provider(backend.usage_provider())
        .current_weekly_remaining(now)
}

#[cfg(test)]
pub(super) fn fleet_row_observed(
    store: &ChatStore,
    repository: &Path,
    parent_tip: Option<&str>,
    child: &str,
    snapshot: Option<ChatHostSnapshotWire>,
) -> Value {
    fleet_row_with_git(
        store,
        parent_tip,
        child,
        store.read_chat_archived(child),
        MAX_FLEET_ROW_BYTES,
        snapshot,
        &mut |arguments| {
            crate::checkout_git_stdout(repository, arguments, "observe a child's branch")
        },
    )
}

fn fleet_row_with_git(
    store: &ChatStore,
    parent_tip: Option<&str>,
    child: &str,
    archived: bool,
    row_bytes: usize,
    snapshot: Option<ChatHostSnapshotWire>,
    git: &mut impl FnMut(&[&str]) -> Result<String>,
) -> Value {
    let snapshot = snapshot.filter(|snapshot| snapshot.identity == child);
    let header = open_chat_log_header(&store.log_path(child)).ok().flatten();
    let setting = store.read_child_setting(child).ok().flatten();
    let report = store.read_child_report(child).ok().flatten();
    let (tip, mut git_unknown_reason) = match header.as_ref().map(|header| {
        let reference = format!("refs/heads/{}", header.branch);
        git(&[
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            &reference,
        ])
        .map(|references| {
            references.lines().find_map(|line| {
                let (tip, name) = line.split_once(' ')?;
                // for-each-ref also lists refs below the requested prefix.
                (name == reference).then(|| tip.to_owned())
            })
        })
    }) {
        Some(Ok(Some(tip))) => (Some(tip), None),
        Some(Err(error)) => (None, Some(bounded(&format!("{error:#}"), 256))),
        _ => (None, Some("No branch tip is recorded.".to_owned())),
    };
    let distance = tip.as_deref().zip(parent_tip).and_then(|(tip, parent)| {
        let result = git(&[
            "rev-list",
            "--left-right",
            "--count",
            &format!("{tip}...{parent}"),
        ]);
        if let Err(error) = &result {
            git_unknown_reason = Some(bounded(&format!("{error:#}"), 256));
        }
        result.ok().and_then(|counts| {
            let mut counts = counts.split_whitespace().map(str::parse::<u64>);
            Some((counts.next()?.ok()?, counts.next()?.ok()?))
        })
    });
    let cards = snapshot
        .as_ref()
        .map(|snapshot| snapshot.questions.clone())
        .or_else(|| store.read_question_cards(child).ok());
    let open = cards.as_ref().map(|cards| {
        cards
            .iter()
            .filter(|card| {
                matches!(
                    card.state,
                    crate::questions::QuestionState::Pending
                        | crate::questions::QuestionState::Sending
                )
            })
            .collect::<Vec<_>>()
    });
    let questions = open.as_ref().map(|cards| {
        cards
            .iter()
            .flat_map(|card| {
                card.questions.iter().map(move |question| json!({
        "card": card.key, "question": question.id, "text": bounded(&question.text, 160),
        "holder": card.routing.holder, "needs_person": card.routing.needs_person,
    }))
            })
            .take(MAX_OPEN_QUESTIONS)
            .collect::<Vec<_>>()
    });
    let question_count = open
        .as_ref()
        .map(|cards| cards.iter().map(|card| card.questions.len()).sum::<usize>());
    let taken_over = setting.as_ref().and_then(|setting| setting.taken_over);
    let waiting_for_person = open
        .as_ref()
        .is_some_and(|cards| cards.iter().any(|card| card.routing.holder.is_none()))
        || snapshot.as_ref().is_some_and(|s| {
            s.pending_diagnostic.is_some()
                || s.pending_prepared_chat.is_some()
                || s.pending_soak.is_some()
        });
    let state = if taken_over.is_some() {
        "taken_over_by_person"
    } else if archived {
        "archived"
    } else if snapshot.as_ref().is_some_and(|s| s.provider_parked) {
        "parked"
    } else if waiting_for_person {
        "waiting_for_person"
    } else if let Some(snapshot) = &snapshot {
        if agent_is_running_for_state(
            &chat_status_from_wire(&snapshot.status),
            snapshot.background_tasks,
            snapshot.live_subordinate_agents,
        ) {
            "running"
        } else {
            "at_rest"
        }
    } else if matches!(store.read_owner_record(child), Ok(None)) {
        "at_rest"
    } else {
        "unknown"
    };
    let parked_on = snapshot.as_ref().filter(|s| s.provider_parked).map(|s| {
        if let Some(wait) = &s.landing_wait {
            json!({"kind": if wait.coordinator { "coordinator_message" } else if wait.children { "children" } else { "landing" }, "wait": wait})
        } else if let Some(wait) = &s.release_check_wait {
            json!({"kind": "release_check", "wait": wait})
        } else if let Some(wait) = &s.restart_wait {
            json!({"kind": "restart", "commit": wait.commit})
        } else if s.flake_gate.as_ref().is_some_and(|g| g.running.is_some()) {
            json!({"kind": "flake_gate"})
        } else if s.build_in_progress {
            json!({"kind": if s.build_authoritative { "gate" } else { "diagnostic" }})
        } else {
            json!({"kind": "unknown"})
        }
    });
    let host_accepted = snapshot
        .as_ref()
        .filter(|s| s.build_ready)
        .map(|s| s.workspace_head_oid.clone());
    let accepted = host_accepted.clone().or_else(|| {
        report
            .as_ref()
            .filter(|report| report.accepted)
            .and_then(|report| report.commit.clone())
    });
    let last_verdict = store
        .read_gate_wait(child)
        .ok()
        .flatten()
        .filter(|wait| !wait.flake_gate && wait.diagnostic.is_none())
        .and_then(|wait| wait.outcome)
        .map(|outcome| bounded(&outcome, 512))
        .unwrap_or_else(|| {
            if host_accepted.is_some() {
                "passed"
            } else {
                "unknown"
            }
            .to_owned()
        });
    let mut spend = store.load_chat_spend(child);
    if let Some(snapshot) = &snapshot {
        spend.spend.absorb(&snapshot.spend);
        if let Some(availability) = &snapshot.spend_availability {
            if availability.unreadable() {
                spend.availability = availability.clone();
            }
        }
    }
    let subtree_summary = coordinator_authority(store, child).map(|_| {
        let members = subtree(store, child);
        let below = members.iter().skip(1).collect::<Vec<_>>();
        let archived = below.iter().filter(|chat| store.read_chat_archived(chat)).count();
        let reported = below.iter().filter(|chat| store.read_child_report(chat).ok().flatten().is_some()).count();
        format!("{} descendants; {archived} archived; {reported} have reported; live states unknown without querying their hosts.", below.len())
    });
    let plan =
        store.read_plan(child).ok().flatten().map(|plan| {
            plan.summary(&|grandchild| super::plan::store_child_view(store, grandchild))
        });
    let last_turn_error = snapshot
        .as_ref()
        .and_then(|s| s.last_turn_error.as_deref())
        .map(|error| bounded(error, 512));
    let background_tasks_overdue = snapshot
        .as_ref()
        .is_some_and(|s| s.background_tasks_overdue && s.live_subordinate_agents == 0);
    let mut row = json!({
        "identity": child,
        "title": store.read_chat_name(child),
        "model": header.as_ref().map(|h| PickerChoice::of_agent(h.agent).diagnostic_name()),
        "state": state, "taken_over_unix_ms": taken_over, "parked_on": parked_on,
        "last_turn_error": last_turn_error,
        "branch_tip": tip, "ahead": distance.map(|d| d.0), "behind": distance.map(|d| d.1),
        "git_unknown_reason": git_unknown_reason,
        "gate": {"mode": setting.as_ref().map(|s| s.gate_mode.key()),
            "running": snapshot.as_ref().map(|s| s.build_in_progress && s.build_authoritative),
            "accepted_commit": accepted, "accepted_commit_source": if host_accepted.is_some() { Some("current_host") } else if accepted.is_some() { Some("report") } else { None },
            "last_verdict": last_verdict},
        "latest_report": report.as_ref().map(|report| json!({"mode": report.mode,
            "interim": report.interim,
            "summary": bounded(&report.summary, MAX_ROW_SUMMARY_BYTES),
            "status": if report.is_findings_only() { "review_completed" } else { "implementation_reported" },
            "merge_offered": !report.is_findings_only(), "reviewed_revision": report.reviewed_revision,
            "commit": report.commit,
            "repositories": report.repositories,
            "evidence_manifest": report.evidence_manifest,
            "reported_unix_ms": report.reported_unix_ms, "accepted": report.accepted,
            "handed": setting.as_ref().map(|s| s.acknowledged == Some(report.reported_unix_ms)),
            "integrated": setting.as_ref().map(|s| report.is_integrated(s))})),
        "open_questions": questions, "open_questions_total": question_count,
        "open_questions_omitted": question_count.map(|n| n.saturating_sub(MAX_OPEN_QUESTIONS)),
        "workspace_allocated_bytes": header.as_ref().and_then(|h| store.read_chat_worktree_usage(child, &h.worktree)),
        "spending_usd": (!spend.availability.unreadable() && spend.spend.recorded()).then(|| spend.spend.total_usd()),
        "spending": spend.availability.label(&spend.spend),
        "subtree_summary": subtree_summary,
        "plan": plan.map(|summary| json!({"done": summary.done, "total": summary.total,
            "blocked": summary.blocked, "line": summary.line(),
            "updated_unix_ms": summary.updated_unix_ms})),
    });
    if background_tasks_overdue {
        row["background_tasks_overdue"] = json!(true);
    }
    // Even escaped question text and future host wait fields cannot make one
    // row unbounded. Keep the identifying facts and count what was left out.
    let too_large =
        |row: &Value| serde_json::to_vec(row).map_or(true, |bytes| bytes.len() > row_bytes);
    if too_large(&row) {
        row["truncation_note"] =
            json!("Question, wait, gate, plan or report details omitted to keep this row bounded.");
        // The delivered report still carries its summary, so it goes before any fact read here.
        if row["latest_report"].is_object() {
            row["latest_report"]["summary"] = Value::Null;
        }
    }
    if too_large(&row) {
        row["open_questions"] = json!([]);
        row["open_questions_omitted"] = json!(question_count);
        row["parked_on"] =
            json!({"kind": "unknown", "detail": "Wait details omitted to keep the row bounded."});
        if too_large(&row) {
            row["gate"]["last_verdict"] = json!("unknown");
            row["git_unknown_reason"] = json!("Git details omitted to keep the row bounded.");
            if let Some(error) = last_turn_error.as_deref() {
                row["last_turn_error"] = json!(bounded(error, 128));
            }
        }
        if too_large(&row) {
            if row["latest_report"].is_object() {
                row["latest_report"]["repositories"] = Value::Null;
            }
            if row["last_turn_error"].is_string() {
                row["last_turn_error"] = json!("Turn error omitted to keep the row bounded.");
            }
            row["plan"] = Value::Null;
            row["subtree_summary"] = Value::Null;
        }
        if too_large(&row) && row["latest_report"].is_object() {
            row["latest_report"]["evidence_manifest"] = Value::Null;
        }
        if too_large(&row) {
            if let Some(title) = row["title"].as_str().map(|title| bounded(title, 48)) {
                row["title"] = json!(title);
            }
        }
    }
    row
}

fn bounded(text: &str, maximum: usize) -> String {
    if text.len() <= maximum {
        return text.to_owned();
    }
    let mut end = maximum;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

use crate::question_routing::{QuestionToolRequest, CALL_ANSWER};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::JoinHandle,
    time::Instant,
};

struct FleetUpdate {
    reply: VmPortalReply,
    complete: bool,
}
pub(super) struct FleetPublisher {
    latest: Arc<Mutex<Option<FleetUpdate>>>,
    signal: mpsc::SyncSender<()>,
}
impl FleetPublisher {
    fn publish(&self, reply: VmPortalReply, complete: bool) {
        if let Ok(mut latest) = self.latest.lock() {
            *latest = Some(FleetUpdate { reply, complete });
        }
        let _ = self.signal.try_send(());
    }
}

/// One collector stays owned until it exits, even after its reply expires.
/// Ending its socket and supervised Git waits is cancellation, never a join
/// on the coordinator's loop.
pub struct FleetObservation {
    #[cfg(test)]
    after_update_read: Option<Box<dyn FnOnce() + Send>>,
    identity: String,
    turn_epoch: u64,
    model: crate::AgentModel,
    deadline: Instant,
    reply: Option<mpsc::SyncSender<VmPortalReply>>,
    latest: Arc<Mutex<Option<FleetUpdate>>>,
    signal: mpsc::Receiver<()>,
    cancellation: Arc<seeddesk_wait::Flag>,
    worker: Option<JoinHandle<()>>,
    finished: Arc<AtomicBool>,
    current: VmPortalReply,
}
impl Drop for FleetObservation {
    fn drop(&mut self) {
        self.cancellation.raise();
    }
}

/// All publications for one request use the same archive decisions, even
/// when the deadline falls before the first child host answers.
#[derive(Clone, Copy)]
struct FleetPage {
    total: usize,
    archived: usize,
    matched: usize,
    offset: usize,
}

fn fleet_reply(
    rows: Vec<Value>,
    page: Option<FleetPage>,
    models: Option<Vec<Value>>,
    partial: bool,
) -> VmPortalReply {
    let next = page.and_then(|page| {
        let end = page.offset + rows.len();
        (end < page.matched).then_some(end)
    });
    let note = next.zip(page).map(|(offset, page)| {
        let omitted = page.matched - offset;
        format!(
            "{omitted} rows omitted. Continue with offset {offset} and the same archive setting."
        )
    });
    VmPortalReply::new(VmPortalOutcome::Ok,
        "Direct-child observations. Null facts are unknown. Accepted commits name their source; report acceptance is historical. Disk is the last stored allocation reading, and spending is what providers recorded. Weekly usage is the best eligible account's fresh reading, as for repair model selection. Incomplete observations do not diagnose a child deadlock.",
        json!({"tool":"fleet_status", "children":rows, "total_children":page.map(|p| p.total),
            "archived_count":page.map(|p| p.archived), "next_offset":next,
            "truncation_note":note, "allowed_models":models, "partial":partial}),
    )
}
fn unknown_fleet_row(identity: &str) -> Value {
    json!({"identity":identity,"title":null,"model":null,"state":"unknown","taken_over_unix_ms":null,
        "parked_on":null,"last_turn_error":null,"branch_tip":null,"ahead":null,"behind":null,
        "git_unknown_reason":"This row was not completed within the fleet observation budget.",
        "gate":{"mode":null,"running":null,"accepted_commit":null,"accepted_commit_source":null,"last_verdict":"unknown"},
        "latest_report":null,"open_questions":null,"open_questions_total":null,"open_questions_omitted":null,
        "workspace_allocated_bytes":null,"spending_usd":null,"subtree_summary":null,"plan":null})
}
fn fleet_refusal(reason: &str) -> VmPortalReply {
    VmPortalReply::new(
        VmPortalOutcome::Refused,
        reason,
        json!({"tool":"fleet_status"}),
    )
}

pub(super) struct FleetInputs {
    options: FleetOptions,
    store: ChatStore,
    identity: String,
    repository: std::path::PathBuf,
    branch: String,
    settings: crate::MutatorSettingsStore,
    deadline: Instant,
    cancellation: Arc<seeddesk_wait::Flag>,
    #[cfg(test)]
    models_completion: Option<Arc<TestFleetModelCompletion>>,
}

/// Hold a completed model reading until the fixture releases it. Cancellation
/// ends the hold too, so a failed test cannot strand the collector worker.
#[cfg(test)]
pub struct TestFleetModelCompletion {
    started: seeddesk_wait::Flag,
    released: seeddesk_wait::Flag,
    published: seeddesk_wait::Flag,
}
#[cfg(test)]
impl TestFleetModelCompletion {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            started: seeddesk_wait::Flag::new().unwrap(),
            released: seeddesk_wait::Flag::new().unwrap(),
            published: seeddesk_wait::Flag::new().unwrap(),
        })
    }
    pub(super) fn started(&self) -> &seeddesk_wait::Flag {
        &self.started
    }
    pub(super) fn published(&self) -> &seeddesk_wait::Flag {
        &self.published
    }
    pub(super) fn release(&self) {
        self.released.raise();
    }
    fn finish(&self, cancellation: &seeddesk_wait::Flag) -> Result<()> {
        use std::os::fd::AsFd;
        self.started.raise();
        seeddesk_wait::first_ready(
            &[
                (self.released.as_fd(), seeddesk_wait::Interest::Readable),
                (cancellation.as_fd(), seeddesk_wait::Interest::Readable),
            ],
            &seeddesk_wait::Forever,
        )?;
        Ok(())
    }
}
impl FleetInputs {
    fn active(&self) -> bool {
        !CALL_ANSWER.expired(self.deadline) && !self.cancellation.is_raised()
    }
    fn git(&self, arguments: &[&str]) -> Result<String> {
        ensure!(self.active(), "fleet observation ended");
        let mut command = seeddesk_agent_git::own_repository_git(&self.repository)?;
        command
            .arg("--no-optional-locks")
            .args(["-c", "diff.autoRefreshIndex=false"])
            .args(arguments);
        crate::command_stdout_until(
            &mut command,
            "observe a fleet branch",
            CALL_ANSWER,
            self.deadline,
            Arc::clone(&self.cancellation),
        )
    }
    pub(super) fn collect(&self, publish: &FleetPublisher) -> Result<VmPortalReply> {
        ensure!(self.active(), "fleet observation ended before it started");
        if let Some(reason) = crate::coordination::quarantine_refusal(&self.store, &self.identity) {
            bail!(reason);
        }
        let authority =
            coordinator_authority(&self.store, &self.identity).context(NOT_A_COORDINATOR)?;
        let mut children = Vec::new();
        for child in self.store.coordinator_children(&self.identity)? {
            if !self.active() {
                return Ok(fleet_reply(Vec::new(), None, None, true));
            }
            children.push((self.store.read_chat_archived(&child), child));
        }
        // Sort by the stored flag once, then identity. Never spend a slot or
        // wait for an archived host ahead of an unarchived child.
        children.sort_unstable();
        let total = children.len();
        let unarchived = children.partition_point(|(archived, _)| !archived);
        let matched = if self.options.include_archived {
            total
        } else {
            unarchived
        };
        let offset = self.options.offset.min(matched);
        let page = Some(FleetPage {
            total,
            archived: total - unarchived,
            matched,
            offset,
        });
        let children = &children[offset..matched.min(offset + self.options.limit)];
        let mut rows = children
            .iter()
            .map(|(_, identity)| unknown_fleet_row(identity))
            .collect::<Vec<_>>();
        publish.publish(fleet_reply(rows.clone(), page, None, true), false);
        let parent_tip = self
            .git(&[
                "rev-parse",
                "--verify",
                &format!("refs/heads/{}^{{commit}}", self.branch),
            ])
            .ok()
            .map(|tip| tip.trim().to_owned());
        let mut models = Vec::new();
        if self.active() {
            let usage = UsageStore::open(&self.repository)
                .ok()
                .and_then(|store| store.read().ok().flatten());
            let settings = self.settings.load()?;
            for choice in
                crate::coordination::coordinator_choices(&authority, &settings.enabled_providers)
            {
                if !self.active() {
                    break;
                }
                models.push(match choice {
                    PickerChoice::Single(model) => json!({"model":model.context_key(),"provider":model.backend_diagnostic_name(),
                        "weekly_remaining_percent":weekly_remaining(model, usage.as_ref(), crate::now_unix_ms())}),
                    PickerChoice::Mixed => json!({"model":"mixed","provider":null,"weekly_remaining_percent":null}),
                });
            }
        }
        #[cfg(test)]
        if let Some(completion) = &self.models_completion {
            completion.finish(&self.cancellation)?;
        }
        let models = self.active().then_some(models);
        // Preserve completed model facts before a child's socket can hold up
        // the rest. At the deadline the partial reply names what was observed.
        publish.publish(fleet_reply(rows.clone(), page, models.clone(), true), false);
        #[cfg(test)]
        if let Some(completion) = &self.models_completion {
            completion.published.raise();
        }
        for (index, (archived, child)) in children.iter().enumerate() {
            if !self.active() {
                break;
            }
            let snapshot = self
                .store
                .read_owner_record(child)
                .ok()
                .flatten()
                .and_then(|owner| {
                    crate::chat_host_snapshot_until(
                        &self.store,
                        &owner.host,
                        self.deadline,
                        &self.cancellation,
                    )
                    .ok()
                })
                .filter(|response| response.ok)
                .and_then(|response| match response.payload {
                    Some(ChatHostWirePayload::Snapshot { snapshot })
                        if snapshot.identity == *child =>
                    {
                        Some(snapshot)
                    }
                    _ => None,
                });
            if !self.active() {
                break;
            }
            let row = fleet_row_with_git(
                &self.store,
                parent_tip.as_deref(),
                child,
                *archived,
                MAX_FLEET_ROW_BYTES.min(FLEET_ROWS_BYTES / children.len()),
                snapshot,
                &mut |arguments| self.git(arguments),
            );
            if !self.active() {
                break;
            }
            rows[index] = row;
            publish.publish(fleet_reply(rows.clone(), page, models.clone(), true), false);
        }
        // The adoption also checks authority; this recheck fences all the
        // potentially slow reads inside the collector's requesting context.
        coordinator_authority(&self.store, &self.identity).context(NOT_A_COORDINATOR)?;
        Ok(fleet_reply(rows, page, models, !self.active()))
    }
}

impl ChatHostRuntime {
    pub(in crate::host::runtime) fn start_fleet_observation(
        &mut self,
        request: QuestionToolRequest,
    ) -> Result<()> {
        self.start_fleet_observation_using(request, |inputs, publish, finished| {
            std::thread::Builder::new()
                .name("mutator-fleet-observation".into())
                .spawn(move || {
                    let result = inputs.collect(&publish).unwrap_or_else(|error| {
                        fleet_refusal(&format!("Fleet observation could not complete: {error:#}"))
                    });
                    publish.publish(result, true);
                    finished.store(true, Ordering::Release);
                })
                .context("start the fleet observation worker")
        })
    }

    fn start_fleet_observation_using(
        &mut self,
        request: QuestionToolRequest,
        spawn: impl FnOnce(FleetInputs, FleetPublisher, Arc<AtomicBool>) -> Result<JoinHandle<()>>,
    ) -> Result<()> {
        let (inputs, publish, mut pending) = self.prepare_fleet_observation(request)?;
        let worker = spawn(inputs, publish, Arc::clone(&pending.finished))?;
        pending.worker = Some(worker);
        self.fleet_observation = Some(pending);
        Ok(())
    }

    pub(super) fn prepare_fleet_observation(
        &self,
        request: QuestionToolRequest,
    ) -> Result<(FleetInputs, FleetPublisher, FleetObservation)> {
        let identity = self.own_identity();
        ensure!(
            self.fleet_observation.is_none(),
            "a fleet observation is still ending; retry after it finishes"
        );
        ensure!(
            self.requesting_turn_is_running(),
            "the requesting turn is no longer running"
        );
        request.call.validate()?;
        let crate::question_routing::QuestionToolCall::Coordinator {
            call: CoordinatorToolCall::FleetStatus(options),
        } = request.call
        else {
            bail!("expected a fleet_status request");
        };
        if let Some(reason) =
            crate::coordination::quarantine_refusal(&self.host.session.ownership.store, &identity)
        {
            bail!(reason);
        }
        coordinator_authority(&self.host.session.ownership.store, &identity)
            .context(NOT_A_COORDINATOR)?;
        let runner = self
            .host
            .session
            .runner
            .as_ref()
            .context("the fleet requester has no provider")?;
        let turn_epoch = runner.turn_epoch;
        let model = runner.identity.model;
        let cancellation = request.cancellation;
        let latest = Arc::new(Mutex::new(None));
        let (sender, signal) = mpsc::sync_channel(1);
        let publish = FleetPublisher {
            latest: Arc::clone(&latest),
            signal: sender,
        };
        let inputs = FleetInputs {
            options,
            store: self.host.session.ownership.store.clone(),
            identity: identity.clone(),
            repository: self.host.session.workspace.canonical_root.clone(),
            branch: self.host.session.workspace.branch.clone(),
            settings: self.host.session.provider_settings.clone(),
            deadline: request
                .deadline
                .checked_sub(crate::host_pressure::dilated(FLEET_REPLY_RESERVE))
                .unwrap_or_else(|| CALL_ANSWER.deadline(std::time::Duration::ZERO)),
            cancellation: Arc::clone(&cancellation),
            #[cfg(test)]
            models_completion: self.fleet_models_completion.clone(),
        };
        let pending = FleetObservation {
            #[cfg(test)]
            after_update_read: None,
            identity,
            turn_epoch,
            model,
            deadline: inputs.deadline,
            reply: Some(request.reply),
            latest,
            signal,
            cancellation,
            worker: None,
            finished: Arc::new(AtomicBool::new(false)),
            current: fleet_reply(Vec::new(), None, None, true),
        };
        Ok((inputs, publish, pending))
    }

    pub(in crate::host::runtime) fn poll_fleet_observation(&mut self) {
        let Some(mut pending) = self.fleet_observation.take() else {
            return;
        };
        let current_turn = self.requesting_turn_is_running()
            && self.own_identity() == pending.identity
            && self.host.session.runner.as_ref().is_some_and(|runner| {
                runner.turn_epoch == pending.turn_epoch && runner.identity.model == pending.model
            });
        if !current_turn
            || self.transcript_durability_frozen
            || self.shutdown_requested_at.is_some()
            || pending.cancellation.is_raised()
        {
            pending.reply.take();
            pending.cancellation.raise();
        }
        // Capture completion before taking the publication. If completion
        // races this read, keep the observation for its next wake instead of
        // treating the interim result as the collector's final result.
        let finished = pending.finished.load(Ordering::Acquire)
            || pending.worker.as_ref().is_some_and(JoinHandle::is_finished);
        let mut complete = false;
        while pending.signal.try_recv().is_ok() {}
        if let Ok(mut latest) = pending.latest.lock() {
            if let Some(update) = latest.take() {
                pending.current = update.reply;
                complete = update.complete;
            }
        }
        #[cfg(test)]
        if let Some(after) = pending.after_update_read.take() {
            after();
        }
        let expired = CALL_ANSWER.expired(pending.deadline);
        if current_turn && (complete || expired || finished) {
            if let Some(reply) = pending.reply.take() {
                let authorized =
                    coordinator_authority(&self.host.session.ownership.store, &pending.identity)
                        .is_some()
                        && crate::coordination::quarantine_refusal(
                            &self.host.session.ownership.store,
                            &pending.identity,
                        )
                        .is_none();
                let response = if !authorized {
                    fleet_refusal(NOT_A_COORDINATOR)
                } else if finished && !complete && !expired {
                    fleet_refusal("The fleet collector ended without a completion.")
                } else {
                    pending.current.clone()
                };
                let _ = reply.try_send(response);
            }
            pending.cancellation.raise();
        }
        if !finished {
            self.fleet_observation = Some(pending);
        }
    }

    pub(in crate::host::runtime) fn fleet_deadline(&self) -> Option<seeddesk_core::clock::Until> {
        self.fleet_observation
            .as_ref()
            .filter(|pending| pending.reply.is_some())
            .map(|pending| CALL_ANSWER.until(pending.deadline))
    }

    pub(in crate::host::runtime) fn fleet_cancellation(
        &self,
    ) -> Option<std::os::fd::BorrowedFd<'_>> {
        use std::os::fd::AsFd;
        self.fleet_observation
            .as_ref()
            .filter(|pending| pending.reply.is_some())
            .map(|pending| pending.cancellation.as_fd())
    }
}

#[cfg(test)]
pub(super) struct TestFleetCompletion {
    publisher: FleetPublisher,
    cancellation: Arc<seeddesk_wait::Flag>,
    finished: Arc<AtomicBool>,
}
#[cfg(test)]
impl TestFleetCompletion {
    pub(super) fn publish(&self, rows: Vec<Value>, total: usize, complete: bool) {
        let page = FleetPage {
            total,
            archived: 0,
            matched: total,
            offset: 0,
        };
        self.publisher
            .publish(fleet_reply(rows, Some(page), None, !complete), complete);
    }
    pub(super) fn unknown_rows(&self, identities: &[String]) -> Vec<Value> {
        let mut identities = identities.to_vec();
        identities.sort();
        identities
            .into_iter()
            .take(crate::coordinator_tools::MAX_FLEET_ROWS)
            .map(|identity| unknown_fleet_row(&identity))
            .collect()
    }
    pub(super) fn finish(&self) {
        self.finished.store(true, Ordering::Release);
    }
    pub(super) fn cancelled(&self) -> bool {
        self.cancellation.is_raised()
    }
}
#[cfg(test)]
impl ChatHostRuntime {
    pub(super) fn test_after_fleet_update_read(&mut self, after: impl FnOnce() + Send + 'static) {
        self.fleet_observation.as_mut().unwrap().after_update_read = Some(Box::new(after));
    }
    pub(super) fn test_fleet_progress(&self) -> Option<&VmPortalReply> {
        self.fleet_observation
            .as_ref()
            .map(|pending| &pending.current)
    }
    pub(super) fn test_finish_fleet_worker(&mut self) {
        if let Some(mut pending) = self.fleet_observation.take() {
            pending.cancellation.raise();
            if let Some(worker) = pending.worker.take() {
                worker.join().unwrap();
            }
        }
    }
    pub(super) fn test_begin_fleet(
        &mut self,
        request: QuestionToolRequest,
    ) -> Result<TestFleetCompletion> {
        let (_, publisher, pending) = self.prepare_fleet_observation(request)?;
        let test = TestFleetCompletion {
            publisher,
            cancellation: Arc::clone(&pending.cancellation),
            finished: Arc::clone(&pending.finished),
        };
        self.fleet_observation = Some(pending);
        Ok(test)
    }
    pub(super) fn test_fail_fleet_start(&mut self, request: QuestionToolRequest) -> Result<()> {
        self.start_fleet_observation_using(request, |_, _, _| {
            bail!("injected worker start failure")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::runtime::test_support::HostTestRig;
    use crate::{ChildGateMode, ChildSetting};

    #[test]
    fn fleet_row_surfaces_last_turn_error_and_overdue_background_tasks_within_budget() {
        let rig = HostTestRig::single(6249);
        let store = rig.store.clone();
        let child = rig.identity.clone();
        let parent = "1111111111111111111111111111111a";
        store
            .write_child_setting(
                &child,
                &ChildSetting::new(parent, ChildGateMode::Mandatory, true),
            )
            .unwrap();
        let tip = crate::test_git::git_head(rig.worktree());

        let unknown = unknown_fleet_row(&child);
        assert_eq!(unknown["last_turn_error"], Value::Null);
        assert!(unknown.get("background_tasks_overdue").is_none());

        let mut snapshot = rig.runtime.snapshot(Some(usize::MAX));
        snapshot.status = "ready".to_owned();
        let clean = fleet_row_observed(
            &store,
            rig.worktree(),
            Some(&tip),
            &child,
            Some(snapshot.clone()),
        );
        assert_eq!(clean["last_turn_error"], Value::Null);
        assert!(clean.get("background_tasks_overdue").is_none());

        snapshot.last_turn_error = Some("INVALID_ARGUMENT (code 400)".to_owned());
        snapshot.background_tasks = 1;
        snapshot.background_tasks_overdue = true;
        let errored = fleet_row_observed(
            &store,
            rig.worktree(),
            Some(&tip),
            &child,
            Some(snapshot.clone()),
        );
        assert_eq!(errored["last_turn_error"], "INVALID_ARGUMENT (code 400)");
        assert_eq!(errored["background_tasks_overdue"], true);

        // Even an oversized escaped error respects the per-row byte budget.
        snapshot.last_turn_error = Some("\u{1}".repeat(512));
        let tight = fleet_row_with_git(
            &store,
            Some(&tip),
            &child,
            false,
            1024,
            Some(snapshot),
            &mut |arguments| {
                crate::checkout_git_stdout(rig.worktree(), arguments, "observe a child's branch")
            },
        );
        assert!(serde_json::to_vec(&tight).unwrap().len() <= 1024, "{tight}");
        assert!(tight["truncation_note"].is_string());
    }

    #[test]
    fn fleet_row_names_the_child_and_drops_its_report_summary_first() {
        let rig = HostTestRig::single(6250);
        let store = rig.store.clone();
        let child = rig.identity.clone();
        store
            .write_child_setting(
                &child,
                &ChildSetting::new(
                    "1111111111111111111111111111111a",
                    ChildGateMode::Mandatory,
                    true,
                ),
            )
            .unwrap();
        let row = |bytes: usize| {
            fleet_row_with_git(&store, None, &child, false, bytes, None, &mut |arguments| {
                crate::checkout_git_stdout(rig.worktree(), arguments, "observe a child's branch")
            })
        };
        assert_eq!(unknown_fleet_row(&child)["title"], Value::Null);
        assert_eq!(row(MAX_FLEET_ROW_BYTES)["title"], Value::Null);
        assert_eq!(row(MAX_FLEET_ROW_BYTES)["latest_report"], Value::Null);

        store.write_chat_name(&child, "Parser für Zeiten").unwrap();
        let mut report = ChildReport {
            evidence_manifest: None,
            mode: crate::ChildReportMode::Implementation,
            interim: false,
            reviewed_revision: None,
            commit: Some("b".repeat(40)),
            repositories: Vec::new(),
            summary: "The parser is done.".to_owned(),
            verified: String::new(),
            open_risks: String::new(),
            accepted: false,
            reported_unix_ms: 7,
        };
        store.write_child_report(&child, &report).unwrap();
        let short = row(MAX_FLEET_ROW_BYTES);
        assert_eq!(short["title"], "Parser für Zeiten");
        assert_eq!(short["latest_report"]["summary"], "The parser is done.");

        // The cut falls inside a two-byte letter and moves to the boundary before it.
        report.summary = format!("x{}", "ü".repeat(500));
        store.write_child_report(&child, &report).unwrap();
        let long = row(MAX_FLEET_ROW_BYTES);
        assert_eq!(
            long["latest_report"]["summary"],
            format!("x{}…", "ü".repeat((MAX_ROW_SUMMARY_BYTES - 1) / 2))
        );
        assert!(long.get("truncation_note").is_none());

        // One byte too little costs the summary and nothing else.
        let size = serde_json::to_vec(&long).unwrap().len();
        let tight = row(size - 1);
        assert!(serde_json::to_vec(&tight).unwrap().len() < size, "{tight}");
        assert!(tight["truncation_note"].is_string());
        assert_eq!(tight["title"], "Parser für Zeiten");
        assert_eq!(tight["latest_report"]["summary"], Value::Null);
        assert_eq!(tight["latest_report"]["commit"], "b".repeat(40));
        assert_eq!(tight["parked_on"], long["parked_on"]);

        // The store bounds a name; a row with no room left cuts it further.
        store.write_chat_name(&child, &"T".repeat(100)).unwrap();
        assert_eq!(row(MAX_FLEET_ROW_BYTES)["title"], "T".repeat(100));
        let smallest = row(1);
        assert_eq!(smallest["identity"], child);
        assert_eq!(smallest["title"], format!("{}…", "T".repeat(48)));
    }
}
