//! A person's handover of a saved wait. The outbox is the commit point:
//! save the chosen model before ending the wait, and let ordinary mixed
//! recovery start it only after the wait has retired its continuation.
use super::{session::is_wait_resume_handover, ChatHostRuntime};
use crate::{
    ChatHostWireRequest, HostCommand, HostCommandRequest, ProviderDispatchState,
    QueuedMessageRecord,
};
use anyhow::{ensure, Result};

const PREFIX: &str = "parked-handover:";

#[derive(Debug)]
struct Refusal(String);
impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Refusal {}

pub(super) fn retryable(error: &anyhow::Error) -> bool {
    !error.is::<Refusal>()
}

pub(super) fn is_parked_handover(item: &str) -> bool {
    item.starts_with(PREFIX)
}

impl ChatHostRuntime {
    pub(super) fn execute_parked_handover(
        &mut self,
        request: &ChatHostWireRequest,
        command: &HostCommand,
    ) -> Result<Option<String>> {
        let HostCommand::Handover { model, .. } = command else {
            return Ok(None);
        };
        let store = self.host.session.ownership.store.clone();
        let identity = self.host.session.workspace.identity.clone();
        let host_request = HostCommandRequest {
            personal_takeover: request.personal_takeover.clone(),
            request_id: request.request_id.clone(),
            deadline_unix_ms: request.deadline_unix_ms,
            durable_item: None,
            command: command.clone(),
        };
        let item = format!("{PREFIX}{}", host_request.item());
        let item_prefix = format!("{PREFIX}{}", host_request.item_prefix());
        let queued = store.read_chat_queued(&identity)?;
        let recorded: Vec<String> = self
            .host
            .session
            .roster
            .as_ref()
            .into_iter()
            .flat_map(|roster| &roster.members)
            .filter_map(|member| member.last_handover.clone())
            .collect();
        for saved in recorded
            .iter()
            .map(String::as_str)
            .chain(queued.iter().filter_map(QueuedMessageRecord::item))
        {
            if saved.starts_with(&item_prefix) {
                ensure!(
                    saved == item,
                    Refusal("This request already names a different model handover.".to_owned())
                );
                self.finish_parked_handover()?;
                return Ok(Some("The model handover is saved.".to_owned()));
            }
        }
        let waiting_resume = matches!(queued.as_slice(),
            [QueuedMessageRecord::Handover { item, dispatch_unknown: ProviderDispatchState::Ready, .. }]
            if is_wait_resume_handover(item));
        if !self.provider_parked() && !waiting_resume {
            return Ok(None);
        }
        ensure!(
            self.core.agent.is_mixed(),
            "only a mixed chat accepts a handover"
        );
        ensure!(
            self.suspension.automatic_actions_allowed(),
            "the saved wait still needs recovery"
        );
        ensure!(
            self.core.status.releases_the_worktree()
                && self.core.background_tasks == 0
                && self.core.live_subordinate_agents == 0
                && self.host.session.subagent_handoff.is_none()
                && self.host.session.runner.as_ref().is_none_or(|runner| runner.stream_ended
                    && runner.delivery_in_flight.is_none()),
            "The previous model is still finishing its work. The handover will retry once it has stopped."
        );
        ensure!(
            queued.is_empty() || waiting_resume,
            Refusal(
                "A message is already waiting for delivery before this model handover.".to_owned()
            )
        );
        let backend = model
            .active_backend()
            .map_err(|error| Refusal(format!("{error:#}")))?;
        // Check only the chosen provider; never inspect credentials or launch the waited model.
        self.host
            .session
            .provider_settings
            .require_provider_enabled(backend)
            .map_err(|error| Refusal(format!("{error:#}")))?;
        crate::agents::verify_provider_executable(
            backend,
            self.executables
                .selected(&self.host.session.provider_settings)?
                .path(backend),
        )
        .map_err(|error| Refusal(format!("{error:#}")))?;
        let HostCommand::Handover { text, fed, .. } = self.mixed_continuation_command(*model)?
        else {
            unreachable!();
        };
        // Rebuild payload from current history (a result may have arrived since request
        // preparation); keep request fingerprint.
        store.write_chat_queued(
            &identity,
            &[QueuedMessageRecord::Handover {
                item,
                text,
                model: *model,
                fed,
                dispatch_unknown: ProviderDispatchState::Ready,
            }],
        )?;
        store.ensure_sidecars_durable()?;
        self.finish_parked_handover()?;
        self.provider_recovery_retry.reset();
        self.provider_queue_recovery_needed = true;
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(Some("The model handover is saved.".to_owned()))
    }

    pub(super) fn finish_parked_handover(&mut self) -> Result<()> {
        if !self.provider_parked() && self.core.usage_limit.is_none() {
            return Ok(());
        }
        let queued = self
            .host
            .session
            .ownership
            .store
            .read_chat_queued(&self.host.session.workspace.identity)?;
        if matches!(queued.as_slice(), [QueuedMessageRecord::Handover { item, .. }]
            if is_parked_handover(item))
        {
            self.end_suspension_for_input(crate::host::wake::WakeCause::Person)?;
            if self.core.usage_limit.is_some() {
                ensure!(
                    self.core.end_usage_limit(
                        "The model handover replaced this chat's automatic provider wait."
                            .to_owned()
                    ),
                    "The provider wait could not be retired durably."
                );
            }
            self.provider_queue_recovery_needed = true;
        }
        Ok(())
    }
}
