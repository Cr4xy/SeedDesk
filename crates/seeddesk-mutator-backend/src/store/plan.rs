//! Chat plan sidecar (`<identity>.plan-v1`), written only by the chat's host under its lifecycle
//! claim and coordinator-tree lock purpose.
//! Read by all windows and linked into agent chat-history views (`scripts/chat_transcript.py
//! --status`); holds only bounded agent text, never user content.

use super::{open_owned_sidecar, ChatStore};
use crate::plan::Plan;
use crate::validate_chat_identity;
use anyhow::{ensure, Context, Result};
use seeddesk_core::lock_diagnostics::CrossProcessLockPurpose;
use std::{io::Read, path::PathBuf};

pub const CHAT_PLAN_SUFFIX: &str = ".plan-v1";
/// Far above the largest plan `crate::plan`'s bounds let a host write.
const MAX_PLAN_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// The same bound, for the agents' view of the store.
pub const MAX_AGENT_VISIBLE_PLAN_BYTES: u64 = MAX_PLAN_FILE_BYTES;

impl ChatStore {
    fn plan_path(&self, identity: &str) -> PathBuf {
        self.directory.join(format!("{identity}{CHAT_PLAN_SUFFIX}"))
    }

    /// The chat's plan, or `None` while it keeps none. A plan that exists
    /// but cannot be trusted is an error, so no reader draws half of one.
    pub fn read_plan(&self, identity: &str) -> Result<Option<Plan>> {
        validate_chat_identity(identity)?;
        read_plan_file(&self.plan_path(identity))
    }

    /// Change the chat's plan under its lifecycle claim: `change` is handed
    /// the stored plan, or a new empty one, and answers the plan to store
    /// with whatever its caller wants back. A refusal stores nothing.
    pub fn change_plan<T>(
        &self,
        identity: &str,
        new_plan: impl FnOnce() -> Plan,
        change: impl FnOnce(&Plan) -> Result<(Plan, T)>,
    ) -> Result<(Plan, T)> {
        validate_chat_identity(identity)?;
        let _lifecycle = self.claim_retained_chat_write(
            identity,
            CrossProcessLockPurpose::WorkspaceCoordinatorSetting,
        )?;
        let current = self.read_plan(identity)?.unwrap_or_else(new_plan);
        let (plan, answer) = change(&current)?;
        plan.validate()?;
        self.replace_content_json(&self.plan_path(identity), &plan)?;
        self.ensure_sidecars_durable()?;
        // Atomic rename replaces the inode, so relink the agent view; refresh failure is non-fatal.
        if let Err(error) =
            crate::publish_chat_to_agent_view(&self.shared_state_directory, identity)
        {
            let _ = crate::diagnostic_line(format!(
                "mutator_plan_agent_view_failed chat={identity} reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        }
        self.publish_chat_change(identity);
        Ok((plan, answer))
    }
}

/// Read one plan file, refusing anything but an owned regular file within
/// its bound.
pub fn read_plan_file(path: &std::path::Path) -> Result<Option<Plan>> {
    let Some((file, metadata)) = open_owned_sidecar(path, "the chat's plan")? else {
        return Ok(None);
    };
    ensure!(
        metadata.len() <= MAX_PLAN_FILE_BYTES,
        "the chat's plan exceeds its {MAX_PLAN_FILE_BYTES} byte bound"
    );
    let bytes = crate::read_content_bytes(file.take(MAX_PLAN_FILE_BYTES + 1))
        .context("read the chat's plan")?;
    ensure!(
        bytes.len() as u64 <= MAX_PLAN_FILE_BYTES,
        "the chat's plan exceeds its {MAX_PLAN_FILE_BYTES} byte bound"
    );
    let plan: Plan = serde_json::from_slice(&bytes).context("decode the chat's plan")?;
    plan.validate()?;
    Ok(Some(plan))
}
