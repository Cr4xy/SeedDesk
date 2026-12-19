//! Handles person-initiated UI presses that widen this chat's coordinator setting (narrowing is
//! written directly by the window).
//! Security boundary: this is the sole place a widening is written; no agent tool can invoke it.

use super::ChatHostRuntime;
use crate::{
    bounded_one_line, chat_host_error_response, diagnostic_line, ChatHostWirePayload,
    ChatHostWireRequest, ChatHostWireResponse, CoordinatorChange, CoordinatorDecisionWire,
    PickerChoice,
};

impl ChatHostRuntime {
    pub fn answer_coordinator_decision(
        &mut self,
        request: &ChatHostWireRequest,
        decision: &CoordinatorDecisionWire,
    ) -> ChatHostWireResponse {
        let refuse = |runtime: &Self, detail: &str| {
            chat_host_error_response(
                Some(request.request_id.clone()),
                &runtime.guardian_epoch,
                runtime.revision,
                detail,
            )
        };
        let identity = self.host.session.workspace.identity.clone();
        let store = self.host.session.ownership.store.clone();
        if let Some(reason) = crate::coordination::quarantine_refusal(&store, &identity) {
            return refuse(self, reason);
        }
        let change = match decision {
            CoordinatorDecisionWire::SwitchOn => CoordinatorChange::SwitchOn {
                own: PickerChoice::of_agent(self.core.agent).key().to_owned(),
            },
            CoordinatorDecisionWire::Allow { key } => CoordinatorChange::Allow { key: key.clone() },
        };
        // Allowing a model needs the mode switched on. The store checks that
        // under the chat's lock, against the setting it is about to replace,
        // and refuses with "Coordinator mode was switched off" otherwise.
        match store.change_coordinator_setting(&identity, &change) {
            Ok(_) => {
                let _ = diagnostic_line(format!(
                    "mutator_coordinator_decision chat={identity} decision={} accepted=true\n",
                    decision.wire()
                ));
                self.success(
                    request,
                    ChatHostWirePayload::Command {
                        outcome: match decision {
                            CoordinatorDecisionWire::SwitchOn => {
                                "Coordinator mode is on.".to_owned()
                            }
                            CoordinatorDecisionWire::Allow { .. } => {
                                "The model is allowed.".to_owned()
                            }
                        },
                        accepted: true,
                    },
                )
            }
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_coordinator_decision chat={identity} decision={} accepted=false reason={}\n",
                    decision.wire(),
                    bounded_one_line(&format!("{error:#}"), 512, "no reason given")
                ));
                refuse(self, &format!("{error:#}"))
            }
        }
    }
}
