//! The window's part in questions between chats (`crate::question_routing`):
//! what it hands every chat's host beside its next snapshot request, and the
//! hosts it starts for that.

use super::*;
use crate::question_routing::{plan, QuestionRoutingUpdate, RoutedChat, UnlistedChat};
use seeddesk_core::application_performance_protocol::ApplicationProcessRole;

/// How long a host started for questions between chats is given before it is
/// asked for again: as long as a conflicted proposal's chat is given.
const QUESTION_HOST_START_HOLD: Duration = Duration::from_secs(30);

impl Mutator {
    /// Idempotently derive routing holds from host snapshots and resend until the host's snapshot
    /// acknowledges them.
    pub(crate) fn follow_questions(&mut self) {
        let now = seeddesk_core::clock::behaviour();
        let store = self.chat_store.clone();
        // Whether each chat's host reads questions between chats, read once
        // for every host process from the marker it left.
        for mut entry in self.chats.maintained_mut() {
            let host = entry
                .shared
                .process_roles
                .iter()
                .find(|role| role.role == ApplicationProcessRole::GuardianChatHost)
                .map(|role| role.process.clone());
            let known = match (&host, &entry.shared.routes_questions) {
                (None, None) => true,
                (Some(host), Some((known, _))) => known == host,
                _ => false,
            };
            if known {
                continue;
            }
            let routes = host.map(|host| {
                let routes = store.read_question_routing_host(entry.identity())
                    == Some((host.pid, host.start_ticks));
                (host, routes)
            });
            entry.shared.routes_questions = routes;
        }
        // A chat whose host answers again can take questions again.
        for entry in self.chats.maintained() {
            if entry.shared.host.is_some() && entry.shared.host_revision > 0 {
                self.question_hosts_unstartable.remove(entry.identity());
            }
        }
        let routed: Vec<RoutedChat<'_>> = self
            .chats
            .maintained()
            .map(|entry| RoutedChat {
                identity: entry.identity(),
                archived: entry.chat.archived,
                deleting: entry.chat.deleting,
                hosted: entry.shared.host.is_some() && entry.shared.host_revision > 0,
                begun: entry.chat.has_agent_input_ever,
                routes_questions: entry
                    .shared
                    .routes_questions
                    .as_ref()
                    .map(|(_, routes)| *routes),
                unstartable: self.question_hosts_unstartable.contains(entry.identity()),
                cards: &entry.shared.questions,
                held: &entry.shared.held_questions,
                outgoing: &entry.shared.child_messages,
                received: &entry.shared.received_parent_messages,
                terminal: &entry.chat.terminal_messages,
            })
            .collect();
        let planned = plan(
            &routed,
            |chat, key| {
                store
                    .read_question_cards(chat)
                    .ok()
                    .map(|cards| cards.into_iter().find(|card| card.key == key))
            },
            |chat| {
                self.chats.by_identity(chat).map_or_else(
                    || UnlistedChat::read(&store, chat),
                    |entry| {
                        if entry.chat.deleting {
                            UnlistedChat::Deleted
                        } else if entry.chat.archived {
                            UnlistedChat::Archived
                        } else {
                            UnlistedChat::Unloaded
                        }
                    },
                )
            },
        );
        drop(routed);
        // Eagerly read unlisted routed chats by name (like user-pressed chats) instead of waiting
        // for the paced background store traversal.
        for identity in &planned.unlisted {
            if !self.awaited_chats.contains_key(identity) {
                let _ = diagnostic_line(format!(
                    "mutator_question_routing_reads_unlisted_chat chat={identity}\n"
                ));
                self.await_chat(identity.clone());
            }
        }
        // Every question this window passes up for its holder is named once,
        // when the window first decides it, though the decision is handed
        // over again until the asking chat's host has taken it.
        for (asker, hold) in &planned.holds {
            let before = self.question_plan.holds.get(asker);
            for update in &hold.updates {
                let QuestionRoutingUpdate::PassedUp {
                    key,
                    by,
                    reason,
                    automatic: true,
                    ..
                } = update
                else {
                    continue;
                };
                if before.is_some_and(|before| before.updates.contains(update)) {
                    continue;
                }
                let _ = diagnostic_line(format!(
                    "mutator_question_passed_up_for_holder chat={asker} question={key} holder={by} reason={}\n",
                    serde_json::to_string(reason).unwrap_or_default()
                ));
            }
        }
        // A chat whose part changed is looked at at once, as one whose wait
        // changed is: the next request carries the change.
        for mut entry in self.chats.maintained_mut() {
            let identity = entry.identity();
            if planned.holds.get(identity) != self.question_plan.holds.get(identity) {
                entry.shared.probe_requested = true;
            }
        }
        let mut start = planned.start_hosts.clone();
        for mut entry in self.chats.maintained_mut() {
            if !entry.chat.question_work_on_disk {
                continue;
            }
            if entry.shared.host.is_some()
                && entry.shared.host_revision > 0
                && entry.shared.liveness != SharedLiveness::Dormant
            {
                // Only an answering host takes over the durable work. A
                // restart leaves the predecessor's active owner record.
                entry.chat.question_work_on_disk = false;
            } else if !entry.chat.archived && !entry.chat.deleting {
                start.insert(entry.identity().to_owned());
            }
        }
        self.question_plan = planned;
        self.question_host_starts.retain(|_, until| now < *until);
        for identity in start {
            if self.question_host_starts.contains_key(&identity) {
                continue;
            }
            let Some(index) = self.chats.index_of(&identity) else {
                continue;
            };
            let entry = &self.chats[index];
            if (entry.shared.host.is_some() && entry.shared.liveness != SharedLiveness::Dormant)
                || matches!(
                    entry.shared.liveness,
                    SharedLiveness::PublicationPending { .. }
                )
                || !entry.chat.has_agent_input_ever
            {
                continue;
            }
            if entry.shared.owner_active && entry.shared.liveness != SharedLiveness::Dormant {
                self.request_shared_owner_probe(index);
                continue;
            }
            // Nobody pressed anything for this one, so the startup goes to
            // the background worker, and the chat is not asked for again
            // until the hold passes.
            if let Err(error) =
                self.start_chat_host(index, FrontendHostStartPurpose::QuestionRouting)
            {
                let _ = diagnostic_line(format!(
                    "mutator_question_routing_host_unstarted chat={identity} reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                self.question_hosts_unstartable.insert(identity.clone());
            }
            self.question_host_starts
                .insert(identity, now + QUESTION_HOST_START_HOLD);
        }
    }

    /// Queue bidirectional chat links before the message so they exist when the agent reads it.
    pub(super) fn record_person_links(&mut self, chat: &str, linked: Vec<String>, message: &str) {
        let linked = linked
            .into_iter()
            .filter(|linked| linked != chat)
            .collect::<Vec<_>>();
        if linked.is_empty() {
            return;
        }
        let store = self.chat_store.clone();
        let (target, message) = (chat.to_owned(), message.to_owned());
        let count = linked.len();
        let queued = self.filesystem(
            format!("chat-links:{chat}"),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Linking chats…"),
            move || store.record_person_links(&target, &linked, &message, crate::now_unix_ms()),
            move |window, result| match result {
                Ok(changed) => {
                    if changed {
                        let _ = diagnostic_line(format!(
                            "mutator_chats_linked_by_person chats={count}\n"
                        ));
                    }
                }
                Err(error) => {
                    window.notice = Some(Notice::navigation_detail(
                        "notice.link_failed",
                        format!("{error:#}"),
                    ));
                    window.frames.invalidate();
                }
            },
        );
        if let Err(error) = queued {
            self.notice = Some(Notice::navigation_detail(
                "notice.the_chats_in_that_message_were_not_linked_with_t_dc5e0f",
                format!("{error:#}"),
            ));
            self.frames.invalidate();
        }
    }

    /// What this window hands `chat`'s host about questions and messages
    /// between chats with its next snapshot request, while there is any.
    pub(super) fn question_routing_hold(
        &self,
        chat: &str,
    ) -> Option<crate::question_routing::QuestionRoutingHold> {
        self.question_plan.holds.get(chat).cloned()
    }
}
