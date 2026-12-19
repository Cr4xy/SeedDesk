//! Resumes chats waiting on a usage, capacity, or sign-in limit when no host runs them (e.g., after
//! a SeedDesk restart).
//! Without this, orphaned limited chats would stall until opened; the started host runs no model
//! until the wait ends.

use super::*;
use crate::{usage_limit_resume_allowed, usage_limit_specific_work_pending};

/// Retry admission only while a known provider-limited chat needs a host.
const USAGE_WAIT_POLL_INTERVAL: Duration = Duration::from_secs(5);
/// How many such chats this window starts at once, for the reason
/// interrupted chats are taken up a couple at a time: each start is a whole
/// chat host, and the person's own next click waits behind the queue.
const MAX_USAGE_WAIT_STARTS_AT_ONCE: usize = 2;
const USAGE_WAIT_RETRY_INITIAL: Duration = Duration::from_secs(5);
const USAGE_WAIT_RETRY_MAX: Duration = Duration::from_secs(300);

#[derive(Debug)]
pub(crate) struct UsageWaitHosts {
    /// One entry per chat asked for, kept for as long as that chat waits, so
    /// a host that keeps going away is asked for less and less often rather
    /// than every few seconds.
    attempts: BTreeMap<String, UsageWaitAttempt>,
    next_check: Option<Instant>,
    dirty: bool,
}

#[derive(Debug)]
struct UsageWaitAttempt {
    attempts: u32,
    next_attempt: Instant,
}

/// Whether a provider-limited chat needs a host started because nothing runs it and it will not
/// continue on its own.
/// continues_by_itself covers merge stages, pending previews, and queued wakes; manager-carried
/// work needs no provider while a landing badge holds nothing.
pub(crate) fn usage_wait_needs_a_host(
    archived: bool,
    waits_for_provider: bool,
    continues_by_itself: bool,
    start_pending: bool,
    liveness: &SharedLiveness,
) -> bool {
    !archived
        && waits_for_provider
        && continues_by_itself
        && !start_pending
        && *liveness == SharedLiveness::Dormant
}

impl Default for UsageWaitHosts {
    fn default() -> Self {
        Self {
            attempts: BTreeMap::new(),
            next_check: None,
            dirty: true,
        }
    }
}

impl UsageWaitHosts {
    pub(super) fn invalidate(&mut self) {
        self.dirty = true;
    }
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.next_check
    }
}

impl Mutator {
    pub(super) fn poll_usage_limited_chats(&mut self) {
        let now = seeddesk_core::clock::behaviour();
        if !std::mem::take(&mut self.usage_wait_hosts.dirty)
            && self
                .usage_wait_hosts
                .next_check
                .is_none_or(|next| now < next)
        {
            return;
        }
        self.usage_wait_hosts.next_check = None;
        if self.guardian_hosts.is_none() {
            return;
        }
        // Forget the chats that no longer wait, so a later wait of theirs
        // starts with no backoff left over from this one.
        let waiting: BTreeSet<&str> = self
            .chats
            .iter()
            .filter(|entry| entry.chat.status.waits_for_provider())
            .map(ChatEntry::identity)
            .collect();
        self.usage_wait_hosts
            .attempts
            .retain(|identity, _| waiting.contains(identity.as_str()));
        if waiting.is_empty() {
            return;
        }
        self.usage_wait_hosts.next_check = Some(now + USAGE_WAIT_POLL_INTERVAL);
        // A window that has not heard the merge manager yet cannot tell a
        // chat still to be continued from one whose work went on to be
        // merged, so it waits until it has.
        let Some(snapshot) = self.merge_manager_model.snapshot.as_deref() else {
            return;
        };
        let running = self.running_generation();
        let mut starting = self
            .chats
            .iter()
            .filter(|entry| {
                entry.shared.host_start_pending
                    && self
                        .usage_wait_hosts
                        .attempts
                        .contains_key(entry.identity())
            })
            .count();
        let candidates: Vec<usize> = self
            .chats
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                if entry.chat.deleting
                    || entry.prepared_deferred
                    || entry.shared.startup_refusal.is_some()
                    || !usage_wait_needs_a_host(
                        entry.chat.archived,
                        entry.chat.status.waits_for_provider(),
                        true,
                        entry.shared.host_start_pending,
                        &entry.shared.liveness,
                    )
                {
                    return false;
                }
                let specific_work_pending = entry.chat.usage_limit.is_some_and(|wait| {
                    self.chat_store
                        .read_chat_queued(entry.identity())
                        .ok()
                        .is_some_and(|queued| {
                            usage_limit_specific_work_pending(
                                entry.identity(),
                                wait,
                                queued.iter().flat_map(|record| record.identities()),
                            )
                        })
                });
                usage_limit_resume_allowed(
                    true,
                    ChatMergeIndicator::for_chat(
                        Some(snapshot),
                        entry.identity(),
                        entry.chat.merged.is_some(),
                        chat_change_is_running(entry, running),
                    ),
                    entry.preview_is_active(),
                    specific_work_pending,
                )
            })
            .map(|(index, _)| index)
            .collect();
        for index in candidates {
            if starting >= MAX_USAGE_WAIT_STARTS_AT_ONCE {
                break;
            }
            let identity = self.chats[index].identity().to_owned();
            let attempt = self.usage_wait_hosts.attempts.get(&identity);
            if attempt.is_some_and(|attempt| now < attempt.next_attempt) {
                continue;
            }
            let attempts = attempt.map_or(0, |attempt| attempt.attempts) + 1;
            // Count the attempt before reading its outcome, so a start this
            // window cannot even ask for backs off as surely as one the
            // guardian refuses.
            self.usage_wait_hosts.attempts.insert(
                identity.clone(),
                UsageWaitAttempt {
                    attempts,
                    next_attempt: now
                        + USAGE_WAIT_RETRY_INITIAL
                            .saturating_mul(1u32 << attempts.min(7).saturating_sub(1))
                            .min(USAGE_WAIT_RETRY_MAX),
                },
            );
            match self.start_chat_host(index, FrontendHostStartPurpose::UsageLimitWait) {
                Ok(()) => {
                    starting += 1;
                    let _ = diagnostic_line(format!(
                        "mutator_usage_wait_host_requested chat={identity} attempt={attempts}\n"
                    ));
                }
                Err(error) => {
                    let _ = diagnostic_line(format!(
                        "mutator_usage_wait_host_unavailable chat={identity} reason={}\n",
                        serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                    ));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_waiting_chat_nothing_runs_is_taken_up() {
        let dormant = SharedLiveness::Dormant;
        assert!(usage_wait_needs_a_host(false, true, true, false, &dormant));
        assert!(!usage_wait_needs_a_host(true, true, true, false, &dormant));
        assert!(!usage_wait_needs_a_host(
            false, false, true, false, &dormant
        ));
        assert!(!usage_wait_needs_a_host(false, true, true, true, &dormant));
        assert!(!usage_wait_needs_a_host(
            false, true, false, false, &dormant
        ));
        assert!(!usage_wait_needs_a_host(
            false,
            true,
            true,
            false,
            &SharedLiveness::Unknown
        ));
    }
}
