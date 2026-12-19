//! Durable launch notices and informational updates carried by a useful input.

use super::{CarriedNotice, ChatSession, PendingMessage};
use crate::{ConversationCore, ProviderToolNotice, ProviderToolState, ProviderTools, ToolRoles};
use anyhow::{ensure, Context, Result};

#[cfg(test)]
mod tests;

impl ChatSession {
    pub(in crate::host::runtime) fn record_provider_tools_launch(
        &mut self,
        roles: ToolRoles,
        models: &[String],
    ) -> Result<()> {
        let mut tools = crate::vm_bridge::offered_tool_names(roles);
        tools.sort();
        self.remember_provider_tools(ProviderTools {
            roles,
            models: models.to_vec(),
            tools,
        })
    }

    fn remember_provider_tools(&mut self, offered: ProviderTools) -> Result<()> {
        let store = &self.ownership.store;
        let identity = &self.workspace.identity;
        let mut previous = store.read_provider_tools(identity)?;
        if let Some(previous) = &mut previous {
            // Strip maintainer tools from legacy records so losing them does not trigger spurious
            // tool-change notices.
            previous.offered.tools.retain(|name| {
                !crate::coordinator_tools::MAINTAINER_TOOL_NAMES.contains(&name.as_str())
            });
        }
        let queued = store.read_chat_queued(identity)?;
        let mut notices = previous
            .as_ref()
            .map(|state| state.notices.clone())
            .unwrap_or_default();
        // A handover's durable retirement proves its prompt no longer needs
        // transport decoration. Single-chat notices move into carried outbox
        // records, whose normal recovery owns them from that point onward.
        notices.retain(|notice| {
            notice.handover.as_ref().is_none_or(|item| {
                queued
                    .iter()
                    .any(|record| record.item() == Some(item.as_str()))
            })
        });
        if let Some(previous) = previous.as_ref().filter(|state| state.offered != offered) {
            // Name exactly the keys captured for this launch, even if a
            // provider setting changed again while its process was starting.
            let models = crate::PickerChoice::ALL
                .into_iter()
                .filter(|choice| {
                    offered
                        .models
                        .iter()
                        .any(|key| key == choice.diagnostic_name())
                })
                .map(|choice| match choice {
                    crate::PickerChoice::Single(model) => {
                        format!("{} ({})", model.full_label(), model.context_key())
                    }
                    crate::PickerChoice::Mixed => "Mixed (mixed)".to_owned(),
                })
                .collect::<Vec<_>>();
            let added = offered
                .tools
                .iter()
                .filter(|name| !previous.offered.tools.contains(name))
                .cloned()
                .collect::<Vec<_>>();
            let removed = previous
                .offered
                .tools
                .iter()
                .filter(|name| !offered.tools.contains(name))
                .cloned()
                .collect::<Vec<_>>();
            let mode = if offered.roles.coordinator {
                "on"
            } else {
                "off"
            };
            let change = if previous.offered.roles.coordinator == offered.roles.coordinator {
                "unchanged"
            } else if previous.offered.roles.coordinator {
                "changed from on"
            } else {
                "changed from off"
            };
            let duty = if offered.roles.child {
                "This chat is a coordinator's child. Report finished work with report_to_coordinator: the exact commit, what changed, what you verified and what is left open. For a completed read-only review use mode=findings_only, omit commit and repositories, and optionally name reviewed_revision; no worktree or gate is required and nothing is offered for merging."
            } else {
                "This chat has no duty to report to a coordinator."
            };
            let models_change = if previous.offered.models == offered.models {
                "are unchanged"
            } else {
                "have changed"
            };
            let text = format!("Mutator changed this provider's tools or coordinator instructions since its previous launch. Coordinator mode is {mode} ({change}). The allowed models {models_change}. Allowed models, in picker order: {}. {duty} Tools added: {}. Tools removed: {}. Continue the current task using these tools and instructions.",
                names(&models), names(&added), names(&removed));
            notices.push(ProviderToolNotice {
                notice: CarriedNotice {
                    item: format!("provider-tools:{}", uuid::Uuid::new_v4()),
                    text,
                    after_message: false,
                    prompt: None,
                },
                handover: None,
                handover_fed: None,
                update: None,
            });
        }
        let state = ProviderToolState { offered, notices };
        store.write_provider_tools(identity, &state)?;
        self.provider_tool_notices = state.notices;
        Ok(())
    }

    /// Recording information is independent of provider starts and suspension.
    /// The sender retains its durable record until this save is acknowledged.
    pub(in crate::host::runtime) fn queue_chat_update(
        &mut self,
        chat: &mut ConversationCore,
        update: &crate::question_routing::ParentMessage,
        text: &str,
        introduction: Option<&str>,
    ) -> Result<()> {
        let identity = &self.workspace.identity;
        let store = &self.ownership.store;
        let item = crate::question_routing::chat_message_item(&update.id);
        let mut state = match store.read_provider_tools(identity)? {
            Some(state) => state,
            None => {
                // Capture the same catalog a provider launch uses, without
                // manufacturing a previous empty catalog or starting one.
                let roles = crate::coordination::tool_roles(store, identity);
                let models = crate::coordination::coordinator_models(
                    store,
                    identity,
                    &self.provider_settings.load()?.enabled_providers,
                );
                let mut tools = crate::vm_bridge::offered_tool_names(roles);
                tools.sort();
                ProviderToolState {
                    offered: ProviderTools {
                        roles,
                        models,
                        tools,
                    },
                    notices: Vec::new(),
                }
            }
        };
        if let Some(existing) = state
            .notices
            .iter()
            .find(|notice| notice.notice.item == item)
        {
            ensure!(
                existing.notice.text == text && existing.update.as_ref() == Some(update),
                "queued update identity conflicts with its saved contents"
            );
            self.provider_tool_notices = state.notices;
            return Ok(());
        }
        match crate::durable_host_command_operation(
            &store.log_path(identity),
            identity,
            crate::HostCommandItemScope::Exact,
            &item,
            &item,
            crate::StableCommandSpeaker::Instruction,
            text,
        )? {
            crate::StableUserOperation::Exact => return Ok(()),
            crate::StableUserOperation::Conflict => {
                anyhow::bail!("queued update conflicts with durable history")
            }
            crate::StableUserOperation::Absent => {}
        }
        let replaced = state
            .notices
            .iter()
            .filter(|notice| {
                notice.handover.is_none()
                    && update.options.progress_key.is_some()
                    && notice.update.as_ref().is_some_and(|old| {
                        old.from == update.from
                            && old.options.progress_key == update.options.progress_key
                    })
            })
            .cloned()
            .collect::<Vec<_>>();
        // History retains each replaced update's text and source. Replacement
        // changes only the future prompt, never the sender's durable history.
        for old in &replaced {
            ensure!(
                chat.apply_and_record(crate::TranscriptRecord::Notice {
                    item: format!("superseded:{}", old.notice.item),
                    text: format!(
                        "Replaceable progress on subject {:?} superseded by update {}:\n{}",
                        old.update
                            .as_ref()
                            .and_then(|update| update.options.progress_key.as_deref()),
                        update.id,
                        old.notice.text
                    ),
                    at_unix_ms: None,
                }),
                "record superseded progress"
            );
        }
        state.notices.retain(|notice| {
            !replaced
                .iter()
                .any(|old| old.notice.item == notice.notice.item)
        });
        if let Some(introduction) = introduction {
            state.notices.push(ProviderToolNotice {
                notice: CarriedNotice {
                    item: format!("chat-introduction:{}", update.id),
                    text: introduction.to_owned(),
                    after_message: true,
                    prompt: None,
                },
                handover: None,
                handover_fed: None,
                update: None,
            });
        }
        state.notices.push(ProviderToolNotice {
            notice: CarriedNotice {
                item,
                text: text.to_owned(),
                after_message: true,
                prompt: None,
            },
            handover: None,
            handover_fed: None,
            update: Some(update.clone()),
        });
        store.write_provider_tools(identity, &state)?;
        self.provider_tool_notices = state.notices;
        let _ =
            crate::diagnostic_line("mutator_updates_queued elapsed_ms=0 records=1\n".to_owned());
        if !replaced.is_empty() {
            let _ = crate::diagnostic_line(format!(
                "mutator_updates_coalesced elapsed_ms=0 records={}\n",
                replaced.len()
            ));
        }
        Ok(())
    }

    /// The writer keeps its copy until useful-input attachment. If routing
    /// refused it while this chat was archived/deleted, that copy is gone.
    /// Restoring this chat must not deliver a previously refused update.
    fn retire_cancelled_chat_updates(
        &mut self,
        chat: &mut ConversationCore,
        input: &PendingMessage,
    ) -> Result<()> {
        let mut sources = std::collections::BTreeMap::new();
        let mut retired = Vec::new();
        // The terminal that prepared this chat keeps no outbox to withdraw an
        // update from: what it wrote stays pending until a turn takes it.
        let terminal = self
            .ownership
            .store
            .read_chat_terminal_preparer(&self.workspace.identity)
            .map(|preparer| preparer.sender);
        for notice in &self.provider_tool_notices {
            let Some(update) = &notice.update else {
                continue;
            };
            if notice.handover.is_some()
                || terminal.as_deref() == Some(update.from.as_str())
                || input
                    .carried()
                    .iter()
                    .any(|held| held.item == notice.notice.item)
            {
                continue;
            }
            let source = sources
                .entry(update.from.clone())
                .or_insert_with(|| self.ownership.store.read_question_routing(&update.from));
            if source.as_ref().is_ok_and(|source| {
                source.as_ref().is_none_or(|source| {
                    !source.outgoing.iter().any(|message| {
                        message.id == update.id && message.chat == self.workspace.identity
                    })
                })
            }) {
                ensure!(chat.apply_and_record(crate::TranscriptRecord::Notice {
                    item: format!("retired:{}", notice.notice.item),
                    text: format!("This update was not sent because its sender no longer has it pending:\n{}", notice.notice.text),
                    at_unix_ms: None,
                }), "retain the retired update in history");
                retired.push(notice.notice.item.clone());
            }
        }
        if retired.is_empty() {
            return Ok(());
        }
        let mut state = self
            .ownership
            .store
            .read_provider_tools(&self.workspace.identity)?
            .context("the pending notice store disappeared")?;
        state
            .notices
            .retain(|notice| !retired.contains(&notice.notice.item));
        self.ownership
            .store
            .write_provider_tools(&self.workspace.identity, &state)?;
        self.provider_tool_notices = state.notices;
        Ok(())
    }

    /// Fence the outbox before retiring a single-chat notice from the sidecar; mixed handovers
    /// decorate transport only while saving their stable outbox identity here for retries.
    pub(in crate::host::runtime) fn carry_provider_tool_notices(
        &mut self,
        chat: &mut ConversationCore,
        message: &PendingMessage,
    ) -> Result<Option<PendingMessage>> {
        if self.provider_tool_notices.is_empty() {
            return Ok(None);
        }
        self.retire_cancelled_chat_updates(chat, message)?;
        let mut message = message.clone();
        let item = message
            .outbox_id()
            .context("provider input has no outbox identity")?
            .to_owned();
        let bound = self
            .provider_tool_notices
            .iter()
            .any(|notice| notice.handover.as_deref() == Some(item.as_str()));
        let carried_updates = message
            .carried()
            .iter()
            .any(|notice| notice.item.starts_with("parent-message:"));
        let mut batch_bytes = 0usize;
        let notices = self
            .provider_tool_notices
            .iter()
            .filter(|notice| {
                if bound {
                    notice.handover.as_deref() == Some(item.as_str())
                } else {
                    notice.handover.is_none()
                        && (!carried_updates
                            || notice.update.is_none()
                            || message
                                .carried()
                                .iter()
                                .any(|held| held.item == notice.notice.item))
                }
            })
            .take_while(|notice| {
                let first = batch_bytes == 0;
                batch_bytes = batch_bytes.saturating_add(notice.notice.text.len());
                first || batch_bytes <= 32 * 1024
            })
            .cloned()
            .collect::<Vec<_>>();
        let newly_attached = notices
            .iter()
            .filter(|notice| {
                notice.update.is_some()
                    && notice.handover.is_none()
                    && !message
                        .carried()
                        .iter()
                        .any(|held| held.item == notice.notice.item)
            })
            .count();
        for notice in &notices {
            if notice.notice.after_message && !message.is_handover() {
                continue;
            }
            let notice = &notice.notice;
            let operation = crate::durable_host_command_operation(
                &self.ownership.store.log_path(&self.workspace.identity),
                &self.workspace.identity,
                crate::HostCommandItemScope::Exact,
                &notice.item,
                &notice.item,
                crate::StableCommandSpeaker::Instruction,
                &notice.text,
            )?;
            ensure!(
                operation != crate::StableUserOperation::Conflict,
                "provider tool notice conflicts with durable history"
            );
            if operation == crate::StableUserOperation::Absent {
                ensure!(
                    chat.push_instruction_message_with_item(Some(&notice.item), &notice.text),
                    "record the provider tool change before dispatch"
                );
            }
        }
        let mut state = self
            .ownership
            .store
            .read_provider_tools(&self.workspace.identity)?
            .context("the provider tool launch record disappeared")?;
        if let PendingMessage::Handover {
            text, model, fed, ..
        } = &mut message
        {
            let prefix = notices
                .iter()
                .filter(|notice| !notice.notice.after_message)
                .map(|notice| format!("=== The Mutator wrote ===\n{}\n\n", notice.notice.text))
                .collect::<String>();
            let suffix = notices
                .iter()
                .filter(|notice| notice.notice.after_message)
                .map(|notice| format!("\n\n=== The Mutator wrote ===\n{}", notice.notice.text))
                .collect::<String>();
            *text = format!("{prefix}{text}{suffix}");
            let mut fed_after = *fed;
            for notice in &notices {
                if let Some(next) = chat.mixed_feed_mark_after(
                    fed_after,
                    *model,
                    &notice.notice.item,
                    crate::Speaker::Instruction,
                ) {
                    fed_after = next;
                }
            }
            state
                .notices
                .retain(|notice| notice.handover.as_ref().is_none_or(|held| held == &item));
            for notice in &mut state.notices {
                if notices
                    .iter()
                    .any(|selected| selected.notice.item == notice.notice.item)
                {
                    notice.handover = Some(item.clone());
                    notice.handover_fed = Some(fed_after);
                }
            }
            self.ownership
                .store
                .write_provider_tools(&self.workspace.identity, &state)?;
            self.provider_tool_notices = state.notices;
        } else {
            let missing = notices
                .iter()
                .filter(|notice| {
                    !message
                        .carried()
                        .iter()
                        .any(|held| held.item == notice.notice.item)
                })
                .map(|notice| notice.notice.clone())
                .collect();
            message.carry(missing);
            let runner = self
                .runner
                .as_mut()
                .context("provider tool notice has no runner")?;
            let front = runner
                .pending
                .front_mut()
                .context("provider tool notice has no queued input")?;
            ensure!(
                front.outbox_id() == Some(item.as_str()),
                "provider tool notice is not for the first queued input"
            );
            *front = message.clone();
            self.store_pending_messages()?;
            self.ownership.store.ensure_sidecars_durable()?;
            state.notices.retain(|notice| {
                !notices
                    .iter()
                    .any(|selected| selected.notice.item == notice.notice.item)
            });
            self.ownership
                .store
                .write_provider_tools(&self.workspace.identity, &state)?;
            self.provider_tool_notices = state.notices;
        }
        if newly_attached > 0 {
            let _ = crate::diagnostic_line(format!(
                "mutator_updates_attached elapsed_ms=0 records={newly_attached}\n"
            ));
        }
        Ok(Some(message))
    }

    pub(in crate::host::runtime) fn routed_updates_in_input(
        &self,
        message: &PendingMessage,
    ) -> usize {
        if message.is_handover() {
            self.provider_tool_notices
                .iter()
                .filter(|notice| {
                    notice.update.is_some() && notice.handover.as_deref() == message.outbox_id()
                })
                .count()
        } else {
            message
                .carried()
                .iter()
                .filter(|notice| notice.item.starts_with("parent-message:"))
                .count()
        }
    }

    /// Acknowledgement advances through launch notices given in transport,
    /// so the next handover does not give the same model its notice again.
    pub(in crate::host::runtime) fn provider_tool_feed_mark(
        &self,
        outbox: &str,
        fed: usize,
    ) -> usize {
        self.provider_tool_notices
            .iter()
            .filter(|notice| notice.handover.as_deref() == Some(outbox))
            .filter_map(|notice| notice.handover_fed)
            .fold(fed, usize::max)
    }
}

fn names(names: &[String]) -> String {
    if names.is_empty() {
        "none".to_owned()
    } else {
        names.join(", ")
    }
}
