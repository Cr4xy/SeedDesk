//! A provider parked until a later SeedDesk session runs the source it needs.
//! Session identity comes from the launch's run ID, broker source and start
//! time from its performance record, and host source from its executable stamp.

use crate::events::mpsc;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Mutex;

use crate::vm_bridge::{VmPortalOutcome, VmPortalReply};
use crate::AgentModel;

pub const TOOL_NAME: &str = "park_until_restarted";
pub const NOTICE_PREFIX: &str = "restart-wait:";
pub const RESUME_PREFIX: &str = "restart-wait-resume:";

pub fn schema() -> Value {
    json!({"type": "object", "properties": {"commit": {
        "type": "string", "pattern": "^[0-9a-f]{40}$", "minLength": 40, "maxLength": 40
    }}, "additionalProperties": false})
}

pub fn parse_commit(arguments: &Value) -> Result<Option<String>> {
    let object = arguments
        .as_object()
        .context("arguments must be an object")?;
    ensure!(
        object.keys().all(|key| key == "commit"),
        "{TOOL_NAME} accepts only commit"
    );
    let commit = object
        .get("commit")
        .map(|value| {
            value
                .as_str()
                .context("commit must be an exact 40-character canonical commit")
        })
        .transpose()?;
    ensure!(
        commit.is_none_or(exact_commit),
        "commit must be an exact lowercase 40-character canonical commit"
    );
    Ok(commit.map(str::to_owned))
}

fn exact_commit(commit: &str) -> bool {
    commit.len() == 40 && crate::gate::git_object_id(commit).is_some()
}

/// Facts of the session this host belongs to. Absent fields are explicitly
/// unknown, never guessed from canonical or installed files.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunningSession {
    pub session: String,
    pub seeddesk_commit: Option<String>,
    pub host_commit: Option<String>,
    /// Approximate to a second, derived from capture time minus session uptime.
    pub started_unix_seconds: Option<u64>,
    pub includes_requested_commit: Option<bool>,
}

impl RunningSession {
    fn validate(&self) -> Result<()> {
        ensure!(
            !self.session.is_empty()
                && self.session.len() <= 128
                && self.session.chars().all(|c| c.is_ascii_graphic()),
            "unknown SeedDesk session"
        );
        ensure!(
            self.seeddesk_commit.as_deref().is_none_or(exact_commit)
                && self.host_commit.as_deref().is_none_or(exact_commit),
            "invalid running source commit"
        );
        ensure!(
            self.includes_requested_commit != Some(true)
                || (self.seeddesk_commit.is_some() && self.host_commit.is_some()),
            "inclusion needs both running source commits"
        );
        Ok(())
    }

    pub fn text(&self, requested: Option<&str>) -> String {
        let start = self
            .started_unix_seconds
            .map(|seconds| {
                format!(
                    "{} (approximately)",
                    crate::manager::send_time_label(seconds.saturating_mul(1000))
                )
            })
            .unwrap_or_else(|| "not yet recorded for this session".to_owned());
        let inclusion = requested
            .map(|commit| {
                format!(
                    "\nRequested commit {commit}: {}.",
                    match self.includes_requested_commit {
                        Some(true) => "included in both running builds",
                        Some(false) => "not included in both running builds",
                        None => "inclusion is not yet known",
                    }
                )
            })
            .unwrap_or_default();
        format!("Running SeedDesk source commit: {}.\nRunning Mutator chat-host source commit: {}.\nSeedDesk session started: {start}.{inclusion}",
            self.seeddesk_commit.as_deref().unwrap_or("not yet recorded for this session"),
            self.host_commit.as_deref().unwrap_or("unknown"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestartWake {
    Restarted,
    Person,
    Mutator,
    TimeUp,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DurableRestartWait {
    pub id: String,
    pub model: AgentModel,
    pub commit: Option<String>,
    pub called_session: String,
    /// Saved with the ending before the continuation is queued, so recovery
    /// queues the same message under the same outbox identity.
    pub woke: Option<RestartWake>,
    pub running: RunningSession,
    /// Present for a timed park: its deadline, not a new session, ends it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timer: Option<crate::timed_park::Timer>,
}

impl DurableRestartWait {
    pub fn validate(&self) -> Result<()> {
        crate::validate_chat_identity(&self.id)?;
        ensure!(
            self.commit.as_deref().is_none_or(exact_commit),
            "invalid requested commit"
        );
        ensure!(
            !self.called_session.is_empty()
                && self.called_session.len() <= 128
                && self.called_session.chars().all(|c| c.is_ascii_graphic()),
            "invalid original session"
        );
        if let Some(timer) = &self.timer {
            timer.validate()?;
            ensure!(self.commit.is_none(), "a timed park waits for no commit");
        }
        ensure!(
            self.woke != Some(RestartWake::TimeUp) || self.timer.is_some(),
            "only a timed park ends when its time is up"
        );
        self.running.validate()
    }

    pub fn satisfied(&self, now_unix_ms: u64) -> bool {
        if let Some(timer) = &self.timer {
            return timer.due(now_unix_ms);
        }
        self.running.session != self.called_session
            && self.running.started_unix_seconds.is_some()
            && (self.commit.is_none() || self.running.includes_requested_commit == Some(true))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestartWaitWire {
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timer: Option<crate::timed_park::TimerWire>,
}

impl RestartWaitWire {
    pub fn bounded(self) -> Option<Self> {
        (self.commit.as_deref().is_none_or(exact_commit)
            && self
                .timer
                .as_ref()
                .is_none_or(crate::timed_park::TimerWire::bounded))
        .then_some(self)
    }
}

pub fn notice(wait: &DurableRestartWait) -> String {
    if let Some(timer) = &wait.timer {
        return crate::timed_park::notice(timer);
    }
    let condition = wait.commit.as_ref().map_or_else(
        || "waiting for the next SeedDesk session".to_owned(),
        |commit| format!("waiting for SeedDesk to restart onto a build containing {commit}"),
    );
    format!("Agent parked: {condition}. Use Restart SeedDesk in the title bar once the needed change has landed. Write to this chat to end the wait early.")
}

pub fn continuation(wait: &DurableRestartWait) -> String {
    if let Some(timer) = &wait.timer {
        return crate::timed_park::continuation(timer, wait.woke);
    }
    let cause = match wait.woke {
        Some(RestartWake::Restarted) => "SeedDesk restarted into the session this wait needed.",
        Some(RestartWake::Mutator) => "The Mutator wrote to you, which ended the wait early.",
        _ => "The person sent new input, which ended the wait early.",
    };
    format!("Mutator resumed this conversation from its wait for a SeedDesk restart.\n{cause}\n{}\nThe wait has ended; call {TOOL_NAME} again to keep waiting. Continue the step that needed the running change, such as make check. Waiting accepted nothing; every gate and acceptance rule still applies.", wait.running.text(wait.commit.as_deref()))
}

pub fn refused_by(tool: &str, reason: impl std::fmt::Display) -> VmPortalReply {
    VmPortalReply::new(
        VmPortalOutcome::Refused,
        format!("Nothing was parked: {reason}"),
        json!({"tool": tool, "parked": false}),
    )
}

#[derive(Debug)]
pub struct RestartParkRequest {
    pub commit: Option<String>,
    /// A timed park, which shares this channel and the host's admission.
    pub timer: Option<crate::timed_park::TimedParkRequest>,
    pub reply: mpsc::SyncSender<VmPortalReply>,
}

impl RestartParkRequest {
    pub fn tool(&self) -> &'static str {
        if self.timer.is_some() {
            crate::timed_park::TOOL_NAME
        } else {
            TOOL_NAME
        }
    }
}

#[derive(Debug)]
pub struct RestartParks {
    sender: mpsc::SyncSender<RestartParkRequest>,
    pending: Mutex<mpsc::Receiver<RestartParkRequest>>,
}

impl Default for RestartParks {
    fn default() -> Self {
        let (sender, pending) = mpsc::sync_channel(2);
        Self {
            sender,
            pending: Mutex::new(pending),
        }
    }
}

impl RestartParks {
    pub fn park(&self, commit: Option<&str>) -> VmPortalReply {
        self.request(commit.map(str::to_owned), None)
    }

    pub fn park_for(&self, request: crate::timed_park::TimedParkRequest) -> VmPortalReply {
        self.request(None, Some(request))
    }

    fn request(
        &self,
        commit: Option<String>,
        timer: Option<crate::timed_park::TimedParkRequest>,
    ) -> VmPortalReply {
        let (reply, answer) = mpsc::sync_channel(1);
        let request = RestartParkRequest {
            commit,
            timer,
            reply,
        };
        let tool = request.tool();
        if self.sender.try_send(request).is_err() {
            return refused_by(tool, "This chat is already handing a wait to Mutator.");
        }
        let watchdog = seeddesk_core::clock::Watchdog::named("mutator.restart_park_answer");
        let deadline = watchdog.deadline(crate::host_pressure::dilated(
            std::time::Duration::from_secs(120),
        ));
        loop {
            match answer.recv_timeout(watchdog.remaining(deadline)) {
                Ok(reply) => return reply,
                Err(mpsc::RecvTimeoutError::Timeout) if !watchdog.expired(deadline) => {}
                _ => return VmPortalReply::new(
                    VmPortalOutcome::Unavailable,
                    "Mutator has not confirmed the wait. Whether this chat is parked is not known.",
                    json!({"tool": tool, "parked": Value::Null}),
                ),
            }
        }
    }

    pub fn take(&self) -> Option<RestartParkRequest> {
        self.pending.lock().ok()?.try_recv().ok()
    }
}

pub fn holds_a_saved_wait(store: &crate::ChatStore, identity: &str) -> bool {
    matches!(store.read_gate_wait(identity), Ok(Some(_)))
        || matches!(store.read_landing_wait(identity), Ok(Some(_)))
        || matches!(store.read_restart_wait(identity), Ok(Some(_)))
        || matches!(store.read_release_check_wait(identity), Ok(Some(_)))
}

/// Named reads on the observation worker close the startup/subscription gap
/// and recover durable work restored by another process after startup.
pub fn chat_needs_restart_resume(
    store: &crate::ChatStore,
    identity: &str,
    session: Option<&str>,
) -> bool {
    holds_a_saved_wait(store, identity)
        || matches!(store.read_chat_queued(identity), Ok(queued) if !queued.is_empty())
        || session.is_some_and(|session| {
            matches!(store.read_restart_notice(identity), Ok(Some(notice)) if notice.session != session)
        })
}

/// Every chat the store holds a saved wait for, in identity order. A listing
/// the store refuses leaves its kind of wait to the notices.
pub fn chats_holding_a_saved_wait(store: &crate::ChatStore) -> std::collections::BTreeSet<String> {
    [
        store.list_gate_waits(),
        store.list_landing_waits(),
        store.list_restart_waits(),
        store.list_release_check_waits(),
    ]
    .into_iter()
    .flatten()
    .flatten()
    .filter(|identity| holds_a_saved_wait(store, identity))
    .collect()
}
