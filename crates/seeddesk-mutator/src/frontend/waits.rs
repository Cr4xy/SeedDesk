//! Window-level wait coordination across chats (each host only sees its own wait): breaks deadlock
//! rings, wakes chats waiting on stopped agents with nothing landing, and lends queue positions
//! from waiters to targets. See crate::wait_graph.

use super::*;
use crate::landing_wait::{
    agent_stopped_reason, manager_landing_record, manager_submission_record, ManagerLandingRecord,
    Until, AGENT_NOT_DONE_REASON,
};
use crate::wait_graph::{LentQueuePlacement, QueueClass, QueueLoan, QueueStanding, WaitGraph};
use std::collections::HashMap;

impl Mutator {
    pub(super) fn wait_graph(&self) -> WaitGraph {
        WaitGraph::from_waits(self.chats.maintained().filter_map(|entry| {
            entry
                .shared
                .landing_wait
                .as_ref()
                .map(|wait| (entry.identity(), wait))
        }))
    }

    /// Tracks idle time for agents with nothing landing, detects wait rings (keeping links until
    /// each chat wakes), and pushes manager records via probe_shared_chat_at.
    /// Waiting chats whose host has not yet received the current records are probed immediately.
    pub(crate) fn follow_waits(&mut self) {
        // Every chat resting with nothing on its way is followed, landed
        // before or not: a wait until done asks about both, a wait for a
        // landing asks the stricter question when it reads one, and a
        // coordinator's children wait follows child chats under rests_as_child.
        let watched_children: BTreeSet<&str> = self
            .chats
            .maintained()
            .filter_map(|entry| {
                entry
                    .shared
                    .landing_wait
                    .as_ref()
                    .filter(|wait| wait.children)
            })
            .flat_map(|wait| wait.chats.iter().map(|chat| chat.chat.as_str()))
            .collect();
        self.agents_at_rest.follow(
            self.chats
                .maintained()
                .filter(|entry| {
                    entry.rests_with_nothing_on_its_way()
                        || ((entry.chat.child.is_some()
                            || watched_children.contains(entry.identity()))
                            && entry.rests_as_child())
                })
                .map(ChatEntry::identity),
            seeddesk_core::clock::behaviour(),
        );
        self.readiness.waits_next = self
            .chats
            .maintained()
            .any(|entry| entry.shared.landing_wait.is_some())
            .then(|| {
                self.agents_at_rest
                    .deadline(seeddesk_core::clock::behaviour(), AGENT_REST_SETTLES_AFTER)
            })
            .flatten();
        if self.waiting_rings.is_empty()
            && self
                .chats
                .maintained()
                .all(|entry| entry.shared.landing_wait.is_none())
        {
            return;
        }
        let graph = self.wait_graph();
        // Approved work of a chat's that the merge manager carries lands
        // without its agent, so a ring breaks there by itself.
        let snapshot = self.merge_manager_model.snapshot.as_deref();
        let on_its_way: BTreeSet<String> = snapshot
            .map(|snapshot| {
                graph
                    .waited_chats()
                    .filter(|chat| manager_landing_record(snapshot, chat).pending)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let found = self
            .waiting_rings
            .follow(&graph, |chat| on_its_way.contains(chat));
        for ring in found {
            let _ = diagnostic_line(format!(
                "mutator_waiting_ring_found chats={} ring={}\n",
                ring.len(),
                ring.join(",")
            ));
        }
        // Parked chats only learn dependency state from window probes; round-robin rotation on long
        // lists once left chats stuck after dependencies landed until selected.
        // Probes immediately whenever current dependency records differ from what the host was last
        // sent.
        let Some(snapshot) = self.merge_manager_model.snapshot.as_deref() else {
            return;
        };
        let due: Vec<String> = self
            .chats
            .maintained()
            .filter(|entry| {
                entry.shared.landing_wait.is_some()
                    && entry.shared.owner_active
                    && !entry.shared.liveness.is_settling()
            })
            .filter_map(|entry| {
                let host = entry.shared.host.as_ref()?;
                let records = self.waited_chat_records(entry, snapshot);
                let handed = entry
                    .shared
                    .landing_records_sent
                    .as_ref()
                    .is_some_and(|(to, sent)| to == host && *sent == records);
                (!handed).then(|| entry.identity().to_owned())
            })
            .collect();
        for identity in due {
            if self.noticed_host_probes.len() < MAX_QUEUED_CHAT_CHANGE_NOTICES
                && !self.noticed_host_probes.contains(&identity)
            {
                self.noticed_host_probes.push_back(identity);
                self.next_shared_poll = Some(seeddesk_core::clock::behaviour());
            }
        }
    }

    /// Builds the merge manager records for chats waited on by entry (readable only at window
    /// level).
    /// Wait targets in a ring or stopped with nothing landing report that status, waking the
    /// waiting agent regardless of host age.
    pub(super) fn waited_chat_records(
        &self,
        entry: &ChatEntry,
        snapshot: &ManagerSnapshot,
    ) -> Vec<ManagerLandingRecord> {
        let Some(wait) = entry.shared.landing_wait.as_ref() else {
            return Vec::new();
        };
        wait.chats
            .iter()
            .map(|chat| {
                if let Some(submission) = &chat.submission {
                    return manager_submission_record(snapshot, &chat.chat, submission);
                }
                let mut record = manager_landing_record(snapshot, &chat.chat);
                if wait.coordinator {
                    // Only a message or a broken relationship ends this wait.
                    // Manager outcomes do not imply that the parent has replied.
                    record = ManagerLandingRecord {
                        submission: None,
                        chat: chat.chat.clone(),
                        landed_oid: None,
                        pending: false,
                        done: false,
                        stopped: self
                            .waiting_rings
                            .reason(entry.identity(), &chat.chat)
                            .map(str::to_owned),
                        landed_repositories: Vec::new(),
                    };
                } else if wait.children {
                    // Children waits watch each child's ring or rest state independently of
                    // earlier landings, pending proposals, or unsubmitted accepted commits.
                    record = ManagerLandingRecord {
                        submission: None,
                        chat: chat.chat.clone(),
                        landed_oid: None,
                        pending: false,
                        done: false,
                        stopped: self
                            .waiting_rings
                            .reason(entry.identity(), &chat.chat)
                            .map(str::to_owned)
                            .or_else(|| self.stopped_child_reason(&chat.chat)),
                        landed_repositories: Vec::new(),
                    };
                } else if wait.until == Until::Done {
                    // Populate done only for Until::Done waits so older hosts never receive an
                    // unreadable field.
                    record.done = self.chat_is_done(&chat.chat);
                    if record.stopped.is_none() && !record.done && !record.pending {
                        record.stopped = self
                            .waiting_rings
                            .reason(entry.identity(), &chat.chat)
                            .map(str::to_owned)
                            .or_else(|| self.stopped_before_done_reason(&chat.chat));
                    }
                } else if record.stopped.is_none() && record.landed_oid.is_none() && !record.pending
                {
                    record.stopped = self
                        .waiting_rings
                        .reason(entry.identity(), &chat.chat)
                        .map(str::to_owned)
                        .or_else(|| self.stopped_agent_reason(&chat.chat));
                }
                record
            })
            .collect()
    }

    /// Explains why a watched child chat came to rest without reporting work.
    /// Provider turn errors and overdue post-turn background commands wake immediately once the
    /// post-turn fence clears; plain rests wait `AGENT_REST_SETTLES_AFTER` so normal turn
    /// handoffs do not falsely wake the coordinator.
    pub(super) fn stopped_child_reason(&self, chat: &str) -> Option<String> {
        let entry = self.chats.by_identity(chat)?;
        if !entry.rests_as_child() {
            return None;
        }
        let immediate = entry.shared.last_turn_error.is_some()
            || (entry.shared.background_tasks_overdue && entry.chat.live_subordinate_agents == 0);
        if !immediate
            && !self.agents_at_rest.stopped(
                chat,
                seeddesk_core::clock::behaviour(),
                AGENT_REST_SETTLES_AFTER,
            )
        {
            return None;
        }
        Some(entry.child_rest_reason())
    }

    fn chat_is_done(&self, chat: &str) -> bool {
        self.chats
            .by_identity(chat)
            .and_then(|entry| entry.chat.done.as_ref())
            .is_some_and(crate::ChatDone::finished)
    }

    /// Explains why chat cannot finish without intervention after resting for
    /// AGENT_REST_SETTLES_AFTER with nothing landing:
    /// either it never marked itself done, or it marked done with work nothing carries to landing.
    pub(super) fn stopped_before_done_reason(&self, chat: &str) -> Option<String> {
        if !self.agents_at_rest.stopped(
            chat,
            seeddesk_core::clock::behaviour(),
            AGENT_REST_SETTLES_AFTER,
        ) || self.proposal_awaits_approval(chat)
        {
            return None;
        }
        let entry = self.chats.by_identity(chat)?;
        if !entry.rests_with_nothing_on_its_way() {
            return None;
        }
        Some(if entry.chat.done.is_some() {
            agent_stopped_reason(entry.work_left_behind())
        } else {
            AGENT_NOT_DONE_REASON.to_owned()
        })
    }

    fn proposal_awaits_approval(&self, chat: &str) -> bool {
        self.merge_manager_model
            .snapshot
            .as_deref()
            .is_some_and(|snapshot| {
                snapshot.proposals.iter().any(|proposal| {
                    matches!(proposal.status, ProposalStatus::AwaitingApproval)
                        && chat_identity_in_proposal(&proposal.chat_id) == Some(chat)
                })
            })
    }

    /// Explains why chat's agent is stuck after resting for AGENT_REST_SETTLES_AFTER with nothing
    /// on its way to land.
    /// A proposal awaiting first approval counts as on its way since approval is the normal path to
    /// landing.
    pub(super) fn stopped_agent_reason(&self, chat: &str) -> Option<String> {
        if !self.agents_at_rest.stopped(
            chat,
            seeddesk_core::clock::behaviour(),
            AGENT_REST_SETTLES_AFTER,
        ) || self.proposal_awaits_approval(chat)
        {
            return None;
        }
        let entry = self.chats.by_identity(chat)?;
        entry
            .rests_without_work_to_land()
            .then(|| agent_stopped_reason(entry.work_left_behind()))
    }

    /// Root index in self.chats for each chat's queue tree (None if deleting; link follows child
    /// records, severed on takeover, no invented placement on missing parents/cycles).
    /// Runs every UI turn over all chats including archived, so non-coordinator chats skip lookups
    /// and coordinator walks sort by identity for deterministic cycle resolution.
    fn queue_tree_roots(
        chats: &[&ChatEntry],
        positions: &HashMap<&str, usize>,
    ) -> Vec<Option<usize>> {
        let parent_of = |index: usize| {
            let child = chats[index]
                .chat
                .child
                .as_ref()
                .filter(|child| child.taken_over.is_none())?;
            positions
                .get(child.parent.as_str())
                .copied()
                .filter(|&parent| !chats[parent].chat.deleting)
        };
        let mut roots: Vec<Option<usize>> = vec![None; chats.len()];
        let mut linked = Vec::new();
        for (index, entry) in chats.iter().enumerate() {
            if entry.chat.deleting {
                continue;
            }
            if parent_of(index).is_some() {
                linked.push(index);
            } else {
                roots[index] = Some(index);
            }
        }
        linked.sort_by(|&left, &right| chats[left].identity().cmp(chats[right].identity()));
        let mut path = Vec::new();
        for start in linked {
            path.clear();
            let mut at = start;
            let root = loop {
                if let Some(root) = roots[at] {
                    break Some(root);
                }
                if path.contains(&at) {
                    break None;
                }
                path.push(at);
                match parent_of(at) {
                    Some(parent) => at = parent,
                    None => break Some(at),
                }
            };
            for &chat in &path {
                roots[chat] = Some(root.unwrap_or(chat));
            }
        }
        roots
    }

    /// Root-to-chat path for each entry in `chats`, matching [`Self::queue_tree_roots`].
    /// Standalone chats, deleting chats, and cycle members return `[index]`.
    fn queue_tree_paths(
        chats: &[&ChatEntry],
        positions: &HashMap<&str, usize>,
        roots: &[Option<usize>],
    ) -> Vec<Vec<usize>> {
        let parent_of = |index: usize| {
            let child = chats[index]
                .chat
                .child
                .as_ref()
                .filter(|child| child.taken_over.is_none())?;
            positions
                .get(child.parent.as_str())
                .copied()
                .filter(|&parent| !chats[parent].chat.deleting)
        };
        (0..chats.len())
            .map(|index| {
                let Some(root) = roots[index] else {
                    return vec![index];
                };
                let mut path = vec![index];
                let mut at = index;
                while at != root {
                    let Some(parent) = parent_of(at) else {
                        return vec![index];
                    };
                    if path.contains(&parent) {
                        return vec![index];
                    }
                    path.push(parent);
                    at = parent;
                }
                path.reverse();
                path
            })
            .collect()
    }

    /// Computes queue lending fields per chat: coordinator trees share root's class, row, and queue
    /// while keeping list order within the group; waits lend between groups and deleting chats keep
    /// only their place.
    /// Runs every UI turn, fast-pathing without name lookups when no chat waits, names a
    /// coordinator, or carries a repair.
    pub(super) fn queue_loans_for(
        &self,
        indices: &[usize],
        places: &[Option<u32>],
    ) -> Vec<QueueLoan> {
        let mut loans = self.legacy_queue_loans_for(indices, places);
        let chats: Vec<&ChatEntry> = indices.iter().map(|&index| &self.chats[index]).collect();
        let positions: HashMap<&str, usize> = chats
            .iter()
            .enumerate()
            .map(|(index, entry)| (entry.identity(), index))
            .collect();
        let roots = Self::queue_tree_roots(&chats, &positions);
        let tree_paths = Self::queue_tree_paths(&chats, &positions, &roots);
        let repairs: BTreeSet<&str> = self
            .scheduler_publications
            .confirmed_repairs()
            .filter_map(|(chat, carries)| carries.then_some(chat))
            .collect();
        let raw = |chat: &str| {
            let index = positions.get(chat).copied();
            crate::store::SchedulerDonor {
                category: match index {
                    Some(index) if chats[index].chat.high_priority => 0,
                    Some(_) if repairs.contains(chat) => 1,
                    _ => 2,
                },
                row: index.and_then(|index| places.get(index).copied().flatten()),
                origin: chat.as_bytes().try_into().expect("validated chat identity"),
                arrived_unix_ms: index.and_then(|index| {
                    let created = chats[index].shared.created_unix_ms;
                    (created != 0).then_some(created)
                }),
            }
        };
        let group = |chat: &str| {
            positions
                .get(chat)
                .and_then(|&index| roots[index])
                .map_or(chat, |root| chats[root].identity())
                .to_owned()
        };
        let donors = self.wait_graph().coherent_donors_in_groups(raw, group);
        for (index, loan) in loans.iter_mut().enumerate() {
            let own = raw(chats[index].identity());
            let root = roots[index].unwrap_or(index);
            let effective = donors
                .get(chats[root].identity())
                .copied()
                .unwrap_or_else(|| raw(chats[root].identity()));
            let tier = match effective.category {
                0 => seeddesk_workflow::sdscheduler_ipc::TIER_HIGH_PRIORITY,
                1 => seeddesk_workflow::sdscheduler_ipc::TIER_MERGE_MANAGER,
                _ => seeddesk_workflow::sdscheduler_ipc::TIER_NORMAL,
            };
            let mut priority = Vec::with_capacity(tree_paths[index].len() + 3);
            priority.push(seeddesk_workflow::sdscheduler_ipc::APP_TIER_MUTATOR);
            priority.push(tier);
            if effective.origin != chats[root].identity().as_bytes() {
                priority.push(seeddesk_workflow::sdscheduler_ipc::row_rank(effective.row));
            }
            for &ancestor in &tree_paths[index] {
                if priority.len() >= seeddesk_workflow::sdscheduler_ipc::MAX_PRIORITY_DEPTH {
                    break;
                }
                priority.push(seeddesk_workflow::sdscheduler_ipc::row_rank(
                    places.get(ancestor).copied().flatten(),
                ));
            }
            loan.authority = Some(crate::store::SchedulerChatStanding {
                category: own.category,
                row: own.row,
                side_queue: chats[root].chat.side_queue,
                effective: (effective.origin != own.origin).then_some(effective),
                priority,
            });
        }
        loans
    }

    fn legacy_queue_loans_for(&self, indices: &[usize], places: &[Option<u32>]) -> Vec<QueueLoan> {
        let chats: Vec<&ChatEntry> = indices.iter().map(|&index| &self.chats[index]).collect();
        let graph = self.wait_graph();
        let carried_repairs = self
            .scheduler_publications
            .confirmed_repairs()
            .any(|(_, carries)| carries);
        let has_tree = chats.iter().any(|entry| {
            entry
                .chat
                .child
                .as_ref()
                .is_some_and(|child| child.taken_over.is_none())
        });
        if graph.is_empty() && !carried_repairs && !has_tree {
            return places
                .iter()
                .map(|&place| QueueLoan {
                    place,
                    ..QueueLoan::default()
                })
                .collect();
        }
        let positions: HashMap<&str, usize> = chats
            .iter()
            .enumerate()
            .map(|(index, entry)| (entry.identity(), index))
            .collect();
        let roots = Self::queue_tree_roots(&chats, &positions);
        let mut carrying = vec![false; chats.len()];
        for (chat, _) in self
            .scheduler_publications
            .confirmed_repairs()
            .filter(|(_, carries)| *carries)
        {
            if let Some(&index) = positions.get(chat) {
                carrying[index] = true;
            }
        }
        let own: Vec<QueueStanding> = chats
            .iter()
            .enumerate()
            .map(|(index, entry)| QueueStanding {
                class: if entry.chat.high_priority {
                    QueueClass::HighPriority
                } else if carrying[index] {
                    QueueClass::MergeManager
                } else {
                    QueueClass::Chat
                },
                place: places.get(index).copied().flatten(),
            })
            .collect();
        let own_standing = |chat: &str| {
            positions.get(chat).map_or(
                QueueStanding {
                    class: QueueClass::Chat,
                    place: None,
                },
                |&index| own[index],
            )
        };
        let group = |chat: &str| {
            positions
                .get(chat)
                .and_then(|&index| roots[index])
                .map_or(chat, |root| chats[root].identity())
                .to_owned()
        };
        let lent = graph.lent_standings_in_groups(own_standing, group);
        let mut tree_root = vec![false; chats.len()];
        for (chat, root) in roots.iter().enumerate() {
            if let Some(root) = *root {
                if root != chat {
                    tree_root[root] = true;
                }
            }
        }
        chats
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let place = places.get(index).copied().flatten();
                let Some(root) = roots[index] else {
                    return QueueLoan {
                        place,
                        ..QueueLoan::default()
                    };
                };
                debug_assert!(!entry.chat.deleting);
                let mine = own[index];
                let standing = lent
                    .get(chats[root].identity())
                    .copied()
                    .unwrap_or(own[root]);
                let placement = tree_root[root].then(|| LentQueuePlacement {
                    standing,
                    side_queue: chats[root].chat.side_queue,
                    list_place: mine.place,
                });
                if standing != mine || placement.is_some() {
                    QueueLoan {
                        place: standing.place,
                        class: (standing.class < mine.class).then_some(standing.class),
                        placement,
                        ..QueueLoan::default()
                    }
                } else {
                    QueueLoan {
                        place,
                        ..QueueLoan::default()
                    }
                }
            })
            .collect()
    }
}
