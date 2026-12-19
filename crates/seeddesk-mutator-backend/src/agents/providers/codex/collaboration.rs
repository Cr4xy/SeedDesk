use serde_json::Value;
use std::collections::BTreeMap;

/// Parent collaboration items and child thread events arrive in either order on one connection;
/// retain unclaimed state until linked to root.
#[derive(Debug, Default)]
pub(in crate::agents) struct CodexCollaborationState {
    descendants: BTreeMap<String, CodexDescendantState>,
    unclaimed_liveness: BTreeMap<String, bool>,
    /// Child relations whose sender has not yet itself been related to the
    /// root. This makes nested spawning independent of cross-thread event
    /// arrival order without counting an unrelated app-server thread.
    unclaimed_relations: BTreeMap<String, BTreeMap<String, CodexRelationHint>>,
}

#[derive(Clone, Copy, Debug)]
struct CodexDescendantState {
    live: bool,
    /// Once this thread has spoken for its own lifecycle, delayed parent-side
    /// projections may still prove the relationship but may not overwrite the
    /// thread's newer state.
    child_lifecycle_observed: bool,
}

#[derive(Clone, Copy, Debug)]
struct CodexRelationHint {
    live: Option<bool>,
    /// Whether this is a current lifecycle report rather than the one-time
    /// parent-side fact that the relationship was created.
    updates_existing: bool,
    /// This relationship arrived in the child thread's own `thread/started`
    /// notification, so its status has the same authority as later child-side
    /// turn and thread-status events.
    child_lifecycle: bool,
}

impl CodexCollaborationState {
    pub(in crate::agents) fn set_root_thread(&mut self, thread_id: &str) {
        self.descendants.remove(thread_id);
        self.unclaimed_liveness.remove(thread_id);
        self.adopt_waiting_children(Some(thread_id), thread_id);
    }

    pub(in crate::agents) fn contains(&self, thread: &str) -> bool {
        self.descendants.contains_key(thread)
    }

    pub(in crate::agents) fn live_count(&self) -> usize {
        self.descendants.values().filter(|state| state.live).count()
    }

    fn is_parent(&self, root_thread_id: Option<&str>, thread_id: &str) -> bool {
        root_thread_id == Some(thread_id) || self.descendants.contains_key(thread_id)
    }

    /// Relate a thread to the root; an earlier child-side observation beats a parent-side
    /// starting hint because a short-lived child can finish before its relation is decoded.
    fn discover(&mut self, root_thread_id: Option<&str>, thread_id: &str, hint: CodexRelationHint) {
        if root_thread_id.is_none() || root_thread_id == Some(thread_id) {
            return;
        }
        if let Some(state) = self.descendants.get_mut(thread_id) {
            if hint.child_lifecycle || (hint.updates_existing && !state.child_lifecycle_observed) {
                if let Some(reported) = hint.live {
                    state.live = reported;
                }
                state.child_lifecycle_observed |= hint.child_lifecycle;
            }
            return;
        }
        let child_liveness = self.unclaimed_liveness.remove(thread_id);
        self.descendants.insert(
            thread_id.to_owned(),
            CodexDescendantState {
                live: child_liveness.or(hint.live).unwrap_or(false),
                child_lifecycle_observed: child_liveness.is_some() || hint.child_lifecycle,
            },
        );
        self.adopt_waiting_children(root_thread_id, thread_id);
    }

    fn adopt_waiting_children(&mut self, root_thread_id: Option<&str>, parent_thread_id: &str) {
        let Some(children) = self.unclaimed_relations.remove(parent_thread_id) else {
            return;
        };
        for (child, hint) in children {
            self.discover(root_thread_id, &child, hint);
        }
    }

    fn relate(
        &mut self,
        root_thread_id: Option<&str>,
        parent_thread_id: &str,
        child_thread_id: &str,
        hint: CodexRelationHint,
    ) {
        if parent_thread_id == child_thread_id {
            return;
        }
        if self.is_parent(root_thread_id, parent_thread_id) {
            self.discover(root_thread_id, child_thread_id, hint);
            return;
        }
        self.unclaimed_relations
            .entry(parent_thread_id.to_owned())
            .or_default()
            .entry(child_thread_id.to_owned())
            .and_modify(|known| {
                if hint.live.is_some() {
                    known.live = hint.live;
                }
                known.updates_existing |= hint.updates_existing;
                known.child_lifecycle |= hint.child_lifecycle;
            })
            .or_insert(hint);
    }

    fn observe_thread_liveness(
        &mut self,
        root_thread_id: Option<&str>,
        thread_id: &str,
        live: bool,
    ) {
        if root_thread_id.is_none() || root_thread_id == Some(thread_id) {
            return;
        }
        match self.descendants.get_mut(thread_id) {
            Some(current) => {
                current.live = live;
                current.child_lifecycle_observed = true;
            }
            None => {
                self.unclaimed_liveness.insert(thread_id.to_owned(), live);
            }
        }
    }

    fn observe_item(
        &mut self,
        root_thread_id: Option<&str>,
        notification_thread_id: Option<&str>,
        notification_method: &str,
        item: &Value,
    ) {
        match item.get("type").and_then(Value::as_str) {
            Some("subAgentActivity") => {
                // Codex 0.146+ emits subAgentActivity on both item/started and item/completed;
                // consume only completion to avoid resurrecting ended work.
                if notification_method != "item/completed" {
                    return;
                }
                let Some(sender) = notification_thread_id else {
                    return;
                };
                let Some(agent_thread_id) = item.get("agentThreadId").and_then(Value::as_str)
                else {
                    return;
                };
                match item.get("kind").and_then(Value::as_str) {
                    Some("started") => {
                        self.relate(
                            root_thread_id,
                            sender,
                            agent_thread_id,
                            CodexRelationHint {
                                live: Some(true),
                                updates_existing: false,
                                child_lifecycle: false,
                            },
                        );
                    }
                    // Interaction says only that a message crossed this
                    // relationship. Its collab call and the child thread's
                    // own status say whether that message began live work.
                    Some("interacted") => {
                        self.relate(
                            root_thread_id,
                            sender,
                            agent_thread_id,
                            CodexRelationHint {
                                live: None,
                                updates_existing: false,
                                child_lifecycle: false,
                            },
                        );
                    }
                    // `completed` is emitted by newer app-server revisions;
                    // accepting it here keeps this decoder forward-compatible
                    // with the lifecycle that already has the same meaning.
                    Some("interrupted" | "completed") => {
                        self.relate(
                            root_thread_id,
                            sender,
                            agent_thread_id,
                            CodexRelationHint {
                                live: Some(false),
                                updates_existing: true,
                                child_lifecycle: false,
                            },
                        );
                    }
                    _ => {}
                }
            }
            Some("collabAgentToolCall") => {
                let Some(sender) = item.get("senderThreadId").and_then(Value::as_str) else {
                    return;
                };
                let in_progress = item.get("status").and_then(Value::as_str) == Some("inProgress");
                let states = item.get("agentsStates").and_then(Value::as_object);
                if let Some(receivers) = item.get("receiverThreadIds").and_then(Value::as_array) {
                    for receiver in receivers.iter().filter_map(Value::as_str) {
                        let reported = states
                            .and_then(|states| states.get(receiver))
                            .and_then(|state| state.get("status"))
                            .and_then(Value::as_str)
                            .and_then(codex_collaboration_agent_liveness);
                        self.relate(
                            root_thread_id,
                            sender,
                            receiver,
                            CodexRelationHint {
                                live: reported.or(in_progress.then_some(true)),
                                updates_existing: reported.is_some(),
                                child_lifecycle: false,
                            },
                        );
                    }
                }
                if let Some(states) = states {
                    for (thread_id, state) in states {
                        let live = state
                            .get("status")
                            .and_then(Value::as_str)
                            .and_then(codex_collaboration_agent_liveness);
                        if let Some(live) = live {
                            self.relate(
                                root_thread_id,
                                sender,
                                thread_id,
                                CodexRelationHint {
                                    live: Some(live),
                                    updates_existing: true,
                                    child_lifecycle: false,
                                },
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub(in crate::agents) fn observe(&mut self, root_thread_id: Option<&str>, message: &Value) {
        let method = message.get("method").and_then(Value::as_str);
        match method {
            Some("thread/started") => {
                let Some(thread) = message.pointer("/params/thread") else {
                    return;
                };
                let Some(thread_id) = thread.get("id").and_then(Value::as_str) else {
                    return;
                };
                let Some(parent_thread_id) = thread.get("parentThreadId").and_then(Value::as_str)
                else {
                    return;
                };
                let live = thread.get("status").and_then(codex_thread_status_liveness);
                self.relate(
                    root_thread_id,
                    parent_thread_id,
                    thread_id,
                    CodexRelationHint {
                        live,
                        updates_existing: true,
                        child_lifecycle: true,
                    },
                );
            }
            Some("thread/status/changed") => {
                if let (Some(thread_id), Some(live)) = (
                    message.pointer("/params/threadId").and_then(Value::as_str),
                    message
                        .pointer("/params/status")
                        .and_then(codex_thread_status_liveness),
                ) {
                    self.observe_thread_liveness(root_thread_id, thread_id, live);
                }
            }
            Some("turn/started") => {
                if let Some(thread_id) = codex_message_thread_id(message) {
                    self.observe_thread_liveness(root_thread_id, thread_id, true);
                }
            }
            Some("turn/completed" | "thread/archived" | "thread/deleted" | "thread/closed") => {
                if let Some(thread_id) = codex_message_thread_id(message) {
                    self.observe_thread_liveness(root_thread_id, thread_id, false);
                }
            }
            Some("item/started" | "item/completed") => {
                if let Some(item) = message.pointer("/params/item") {
                    self.observe_item(
                        root_thread_id,
                        message.pointer("/params/threadId").and_then(Value::as_str),
                        method.unwrap_or_default(),
                        item,
                    );
                }
            }
            _ => {}
        }
    }
}

fn codex_thread_status_liveness(status: &Value) -> Option<bool> {
    match status.get("type").and_then(Value::as_str) {
        Some("active") => Some(true),
        Some("idle" | "systemError" | "notLoaded") => Some(false),
        _ => None,
    }
}

fn codex_collaboration_agent_liveness(status: &str) -> Option<bool> {
    match status {
        "pendingInit" | "running" => Some(true),
        "interrupted" | "completed" | "errored" | "shutdown" | "notFound" => Some(false),
        _ => None,
    }
}

fn codex_message_thread_id(message: &Value) -> Option<&str> {
    message
        .pointer("/params/threadId")
        .and_then(Value::as_str)
        .or_else(|| {
            (message.get("method").and_then(Value::as_str) == Some("thread/started"))
                .then(|| message.pointer("/params/thread/id").and_then(Value::as_str))
                .flatten()
        })
}

pub(in crate::agents) fn codex_message_belongs_to_root(
    root_thread_id: Option<&str>,
    message: &Value,
) -> bool {
    match (root_thread_id, codex_message_thread_id(message)) {
        (Some(root), Some(message_thread)) => root == message_thread,
        // Startup responses and older protocol fixtures carry no thread ID;
        // before the root identity is known there cannot be a descendant.
        (_, None) | (None, Some(_)) => true,
    }
}
