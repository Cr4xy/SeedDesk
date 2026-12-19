use super::{QueuedMessageRecord, OWNER_RELEASE_RETRY_INITIAL, OWNER_RELEASE_RETRY_MAX};
use crate::{
    diagnostic_line, AgentModel, BuildReadiness, ChatAgent, ChatStore,
    GuardianHostedChatDescriptor, HotReloadEligibility,
};
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::lock_diagnostics::CrossProcessLockPurpose;
use std::time::{Duration, Instant};

#[derive(Debug, Default)]
pub struct OwnerReleaseRetry {
    failures: u32,
    pub next_attempt: Option<Instant>,
    reported: bool,
}

pub fn owner_release_retry_delay(failures: u32) -> Duration {
    let exponent = failures.saturating_sub(1).min(7);
    OWNER_RELEASE_RETRY_INITIAL
        .saturating_mul(1_u32 << exponent)
        .min(OWNER_RELEASE_RETRY_MAX)
}

impl OwnerReleaseRetry {
    pub fn ready(&self, now: Instant) -> bool {
        self.next_attempt.is_none_or(|next| now >= next)
    }

    pub fn failed(&mut self, now: Instant) -> bool {
        self.failures = self.failures.saturating_add(1);
        self.next_attempt = Some(now + owner_release_retry_delay(self.failures));
        !std::mem::replace(&mut self.reported, true)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum OwnerReleaseAttempt {
    Waiting,
    Released,
    Failed { report: bool, error: String },
}

pub fn attempt_owner_release(
    retry: &mut OwnerReleaseRetry,
    now: Instant,
    release: impl FnOnce() -> Result<()>,
) -> OwnerReleaseAttempt {
    if !retry.ready(now) {
        return OwnerReleaseAttempt::Waiting;
    }
    match release() {
        Ok(()) => OwnerReleaseAttempt::Released,
        Err(error) => OwnerReleaseAttempt::Failed {
            report: retry.failed(now),
            error: format!("{error:#}"),
        },
    }
}

pub fn durably_release_chat_owner_observed(
    store: &ChatStore,
    identity: &str,
    host: &GuardianHostedChatDescriptor,
    fence: impl FnOnce(&ChatStore) -> Result<()>,
) -> Result<()> {
    store.write_owner_host(identity, host, false)?;
    // Unconditional fence required: write_owner_host may commit its rename even if dir fsync fails,
    // so host exit must wait for durable proof.
    fence(store)
}

pub fn durably_release_chat_owner(
    store: &ChatStore,
    identity: &str,
    host: &GuardianHostedChatDescriptor,
) -> Result<()> {
    durably_release_chat_owner_observed(store, identity, host, |store| {
        store.ensure_sidecars_durable()
    })
}

pub fn durably_activate_chat_owner_observed(
    store: &ChatStore,
    identity: &str,
    host: &GuardianHostedChatDescriptor,
    activation_fence: impl FnOnce(&ChatStore) -> Result<()>,
    rollback_fence: impl FnOnce(&ChatStore) -> Result<()>,
) -> Result<()> {
    store.write_owner_host(identity, host, true)?;
    if let Err(activation_error) = activation_fence(store) {
        // Atomic rename is already the logical commit even if dir fsync fails; roll the socket back
        // to inactive and fence before failing.
        if let Err(rollback_error) =
            durably_release_chat_owner_observed(store, identity, host, rollback_fence)
        {
            bail!(
                "chat-host ownership activation could not be fenced ({activation_error:#}); its inactive rollback also failed ({rollback_error:#})"
            );
        }
        return Err(activation_error).context("fence active chat-host ownership");
    }
    Ok(())
}

pub fn durably_activate_chat_owner(
    store: &ChatStore,
    identity: &str,
    host: &GuardianHostedChatDescriptor,
) -> Result<()> {
    durably_activate_chat_owner_observed(
        store,
        identity,
        host,
        |store| store.ensure_sidecars_durable(),
        |store| store.ensure_sidecars_durable(),
    )
}

pub fn release_failed_chat_host_start(store: &ChatStore, identity: &str) -> Result<()> {
    let Some(_cleanup_claim) =
        store.claim_chat_ownership(identity, CrossProcessLockPurpose::ChatOwnershipCleanup)?
    else {
        // Flock held elsewhere: another process owns publication decisions now; never overwrite its
        // sidecar.
        return Ok(());
    };
    // Retire any active endpoint under this lock, not just ours: an intervening failed recovery may
    // have left a predecessor's behind.
    if let Some(owner) = store
        .read_owner_record(identity)?
        .filter(|owner| owner.active)
    {
        durably_release_chat_owner(store, identity, &owner.host)?;
    }
    Ok(())
}

pub fn restore_failed_chat_host_recovery(
    store: &ChatStore,
    identity: &str,
    failed_socket: &str,
    previous_host: &GuardianHostedChatDescriptor,
) -> Result<()> {
    let Some(_cleanup_claim) =
        store.claim_chat_ownership(identity, CrossProcessLockPurpose::ChatOwnershipCleanup)?
    else {
        // A later live host or recovery attempt owns every subsequent
        // publication decision.
        return Ok(());
    };
    let Some(owner) = store.read_owner_record(identity)? else {
        return Ok(());
    };
    if !owner.active || owner.host.ipc_socket_name != failed_socket {
        // The predecessor marker is already intact, or a later Stop/owner
        // transition won. In neither case may this failed attempt overwrite
        // it.
        return Ok(());
    }
    store.write_owner_record(identity, previous_host, true, owner.last_stop)?;
    store
        .ensure_sidecars_durable()
        .context("fence restored crash-recovery ownership marker")
}

pub fn validate_chat_host_recovery_fence(
    store: &ChatStore,
    identity: &str,
    expected_owner: Option<&str>,
) -> Result<()> {
    if let Some(expected_owner) = expected_owner {
        ensure!(
            store.active_owner_matches(identity, expected_owner)?,
            "the chat's durable owner changed or stopped before crash recovery acquired it"
        );
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatHostQueueRecovery {
    None,
    SingleAgent,
    Mixed(AgentModel),
}

/// Leave a mixed chat's durable outbox holding exactly `retained`, fenced, so
/// that whatever reads it next — this host's provider startup, or the one
/// after the next power cut — sees the same queue this recovery decided on.
pub fn retire_mixed_queue(
    store: &ChatStore,
    identity: &str,
    retained: &[QueuedMessageRecord],
) -> Result<()> {
    store.write_chat_queued(identity, retained)?;
    store
        .ensure_sidecars_durable()
        .context("fence recovered mixed-chat queue retirement")
}

/// Determines which provider must exist before a recovered host is dormant so durable work is not
/// stranded. Requires holding the chat flock; run_agent re-validates records before dispatch.
pub fn chat_host_queue_recovery(
    store: &ChatStore,
    identity: &str,
    agent: ChatAgent,
    transcript_messages_total: usize,
) -> Result<ChatHostQueueRecovery> {
    store
        .ensure_sidecars_durable()
        .context("fence durable outbox state before chat-host recovery")?;
    let queued = store.read_chat_queued(identity)?;
    if queued.is_empty() {
        return Ok(ChatHostQueueRecovery::None);
    }
    match agent {
        ChatAgent::Single { .. } => {
            ensure!(
                queued.iter().all(|record| matches!(
                    record,
                    QueuedMessageRecord::User { .. } | QueuedMessageRecord::Instruction { .. }
                )),
                "single-agent chat outbox contains a model handover"
            );
            Ok(ChatHostQueueRecovery::SingleAgent)
        }
        ChatAgent::Mixed => {
            // Only handovers cross a process boundary in a mixed chat; non-handover entries are
            // already in the transcript and belonged to the dead turn.
            let handovers = queued
                .iter()
                .filter(|record| matches!(record, QueuedMessageRecord::Handover { .. }))
                .count();
            ensure!(
                handovers <= 1,
                "mixed chat recovery requires at most one queued handover, found {handovers}"
            );
            let Some(QueuedMessageRecord::Handover {
                item, model, fed, ..
            }) = queued.first()
            else {
                ensure!(
                    handovers == 0,
                    "mixed chat outbox queues a handover behind a message"
                );
                retire_mixed_queue(store, identity, &[])?;
                let _ = diagnostic_line(format!(
                    "mutator_mixed_undelivered_messages_recorded chat={identity} messages={}\n",
                    queued.len()
                ));
                return Ok(ChatHostQueueRecovery::None);
            };
            ensure!(
                *fed <= transcript_messages_total,
                "queued handover feed boundary {fed} exceeds the durable transcript total {transcript_messages_total}"
            );
            let roster = store.read_mixed_roster(identity)?;
            if let Some(member) = roster
                .member(*model)
                .filter(|member| member.last_handover.as_deref() == Some(item.as_str()))
            {
                ensure!(
                    member.fed >= *fed,
                    "committed queued handover {item:?} records feed {} below its required boundary {fed}",
                    member.fed
                );
                // Provider acceptance and fed state were durable before the crash while outbox
                // cleanup was not; finish clearing the outbox instead of replaying or waking a
                // dormant model.
                retire_mixed_queue(store, identity, &[])?;
                return Ok(ChatHostQueueRecovery::None);
            }
            let model = *model;
            if queued.len() > 1 {
                let retained = queued[..1].to_vec();
                retire_mixed_queue(store, identity, &retained)?;
                let _ = diagnostic_line(format!(
                    "mutator_mixed_undelivered_messages_recorded chat={identity} messages={}\n",
                    queued.len().saturating_sub(1)
                ));
            }
            Ok(ChatHostQueueRecovery::Mixed(model))
        }
    }
}

pub fn chat_host_may_restore_without_provider(
    queue_recovery: ChatHostQueueRecovery,
    build_readiness: BuildReadiness,
    eligibility: &HotReloadEligibility,
) -> bool {
    queue_recovery == ChatHostQueueRecovery::None
        && (build_readiness == BuildReadiness::Ready
            || matches!(
                eligibility,
                HotReloadEligibility::PreviewIncompatible { .. }
            ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    #[test]
    fn an_unfenced_owner_activation_rolls_back_and_unpublishes_its_endpoint() {
        let (_temporary, store) = test_chat_store();
        let identity = "0000000000000000000000000000002a";
        let ipc = "i-42-09abcdef.sock";
        let host = test_host_descriptor(identity, ipc, 42);
        let ipc_path = store.directory.join(ipc);
        let rollback_fenced = std::cell::Cell::new(false);

        let error = {
            let _ipc_server = ChatHostIpcServer::start(
                &store,
                ipc,
                "11111111-2222-4333-8444-555555555555",
                "0123456789abcdef0123456789abcdef",
                Arc::new(vm_controller::VmGateway::new()),
            )
            .unwrap();
            assert!(ipc_path.exists());
            durably_activate_chat_owner_observed(
                &store,
                identity,
                &host,
                |_| Err(anyhow::anyhow!("injected activation fence failure")),
                |_| {
                    rollback_fenced.set(true);
                    Ok(())
                },
            )
            .unwrap_err()
        };

        assert!(format!("{error:#}").contains("injected activation fence failure"));
        assert!(rollback_fenced.get());
        let owner = store.read_owner_record(identity).unwrap().unwrap();
        assert_eq!(owner.host, host);
        assert!(!owner.active);
        assert!(!ipc_path.exists());
    }

    #[test]
    fn a_second_failed_start_retires_the_first_stale_active_endpoint() {
        let (_temporary, store) = test_chat_store();
        let identity = "0000000000000000000000000000002b";
        let first = test_host_descriptor(identity, "i-42-first-failed.sock", 42);
        store.write_owner_host(identity, &first, true).unwrap();

        // A second attempt can acquire the claim before the first guardian's
        // cleanup. That cleanup must defer rather than overwrite the holder.
        let second_claim = store
            .claim_chat_ownership(identity, CrossProcessLockPurpose::ChatOwnershipHost)
            .unwrap()
            .expect("second startup owns the chat while it initializes");
        release_failed_chat_host_start(&store, identity).unwrap();
        assert!(store.read_owner_record(identity).unwrap().unwrap().active);

        // If the second attempt then fails before publishing its own socket,
        // the only durable endpoint still names the first dead attempt. Once
        // the second child has released its claim, cleanup must retire it.
        drop(second_claim);
        release_failed_chat_host_start(&store, identity).unwrap();
        let released = store.read_owner_record(identity).unwrap().unwrap();
        assert_eq!(released.host, first);
        assert!(!released.active);
    }

    #[test]
    fn failed_host_start_cleanup_never_overwrites_a_live_claim_holder() {
        let (_temporary, store) = test_chat_store();
        let identity = "0000000000000000000000000000002c";
        let failed = test_host_descriptor(identity, "i-42-failed-live.sock", 42);
        store.write_owner_host(identity, &failed, true).unwrap();
        let _live_claim = store
            .claim_chat_ownership(identity, CrossProcessLockPurpose::ChatOwnershipHost)
            .unwrap()
            .expect("test holds the replacement ownership claim");

        release_failed_chat_host_start(&store, identity).unwrap();

        let current = store.read_owner_record(identity).unwrap().unwrap();
        assert_eq!(current.host, failed);
        assert!(current.active);
    }

    #[test]
    fn failed_crash_recovery_keeps_retry_authority_until_the_provider_lease_releases() {
        let (_temporary, store) = test_chat_store();
        let identity = "0000000000000000000000000000002d";
        let crashed = test_host_descriptor(identity, "i-42-crashed.sock", 42);
        let failed_recovery = test_host_descriptor(identity, "i-43-failed-recovery.sock", 43);
        store.write_owner_host(identity, &crashed, true).unwrap();
        let provider = store
            .claim_chat_process_presence(identity)
            .unwrap()
            .expect("crashed host's provider tree still owns its lease");

        // Failure before publication leaves the original crash marker
        // active, so guardian backoff can retry when the old sandbox exits.
        restore_failed_chat_host_recovery(
            &store,
            identity,
            &failed_recovery.ipc_socket_name,
            &crashed,
        )
        .unwrap();
        let original = store.read_owner_record(identity).unwrap().unwrap();
        assert!(original.active);
        assert_eq!(original.host, crashed);
        assert!(store
            .probe_chat_process_exclusion(identity)
            .unwrap()
            .is_none());

        // Failure after the replacement published must roll its now-dead
        // socket back to the same recoverable predecessor marker.
        store
            .write_owner_host(identity, &failed_recovery, true)
            .unwrap();
        restore_failed_chat_host_recovery(
            &store,
            identity,
            &failed_recovery.ipc_socket_name,
            &crashed,
        )
        .unwrap();
        let restored = store.read_owner_record(identity).unwrap().unwrap();
        assert!(restored.active);
        assert_eq!(restored.host, crashed);

        drop(provider);
        // Flock fd presence is inherited across fork until every copy or exec closes it, matching
        // how a guardian may briefly see an exiting sandbox and retry its nonblocking probe.
        let deadline = test_deadline(Duration::from_secs(2));
        assert!(
            seeddesk_wait::lock_free(&store.process_lock_path(identity), &|| {
                seeddesk_test_seal::hang_guard::remaining(deadline)
            })
            .unwrap(),
            "the next recovery is admitted once the crashed sandbox really exits"
        );
        drop(
            store
                .probe_chat_process_exclusion(identity)
                .unwrap()
                .expect("the next recovery is admitted once the fence is free"),
        );
    }

    #[test]
    fn failed_crash_recovery_never_resurrects_a_later_stop() {
        let (_temporary, store) = test_chat_store();
        let identity = "0000000000000000000000000000002e";
        let crashed = test_host_descriptor(identity, "i-42-crashed-stop.sock", 42);
        let failed_recovery = test_host_descriptor(identity, "i-43-failed-stop.sock", 43);
        store
            .record_host_stop(
                identity,
                &failed_recovery,
                "99999999-aaaa-4bbb-8ccc-dddddddddddd",
                [51; 32],
                true,
            )
            .unwrap();

        restore_failed_chat_host_recovery(
            &store,
            identity,
            &failed_recovery.ipc_socket_name,
            &crashed,
        )
        .unwrap();

        let stopped = store.read_owner_record(identity).unwrap().unwrap();
        assert!(!stopped.active);
        assert_eq!(stopped.host, failed_recovery);
        assert_eq!(
            stopped
                .last_stop
                .as_ref()
                .and_then(DurableHostStop::explicit_request_id),
            Some("99999999-aaaa-4bbb-8ccc-dddddddddddd")
        );
    }

    #[test]
    fn delayed_crash_recovery_cannot_resurrect_a_stopped_new_owner() {
        let (_temporary, store) = test_chat_store();
        let identity = "0000000000000000000000000000001a";
        let crashed = test_host_descriptor(identity, "i-42-crashed-late.sock", 42);
        let replacement = test_host_descriptor(identity, "i-43-stopped-replacement.sock", 43);
        store.write_owner_host(identity, &crashed, true).unwrap();

        // The old guardian queues recovery, but before its host can reacquire
        // the flock another guardian takes the chat and durably stops it.
        store
            .write_owner_host(identity, &replacement, false)
            .unwrap();
        let _claim = store
            .claim_chat_ownership(identity, CrossProcessLockPurpose::ChatOwnershipHost)
            .unwrap()
            .expect("stopped replacement releases the chat claim");
        let mut provider_started = false;
        if validate_chat_host_recovery_fence(&store, identity, Some(&crashed.ipc_socket_name))
            .is_ok()
        {
            provider_started = true;
        }
        assert!(
            !provider_started,
            "stale recovery must fail before ChatSession startup"
        );
        let owner = store.read_owner_record(identity).unwrap().unwrap();
        assert_eq!(owner.host, replacement);
        assert!(!owner.active);
    }

    #[test]
    fn failed_owner_release_reports_once_and_retries_with_bounded_backoff() {
        let origin = seeddesk_core::clock::behaviour();
        let mut retry = OwnerReleaseRetry::default();
        assert!(retry.ready(origin));
        assert!(retry.failed(origin), "the first failure is reportable");
        assert!(!retry.ready(origin));
        let first = owner_release_retry_delay(1);
        assert!(!retry.ready(origin + first - Duration::from_millis(1)));
        assert!(retry.ready(origin + first));
        assert!(
            !retry.failed(origin + first),
            "persistent failure never floods diagnostics or the transcript"
        );
        assert_eq!(owner_release_retry_delay(u32::MAX), OWNER_RELEASE_RETRY_MAX);
    }

    #[test]
    fn host_exit_waits_until_owner_release_is_durably_fenced() {
        let (_temporary, store) = test_chat_store();
        let identity = "0000000000000000000000000000001c";
        let host = test_host_descriptor(identity, "i-42-owner-release.sock", 42);
        let stop = DurableHostStop {
            request_id: "66666666-7777-4888-8999-aaaaaaaaaaaa".to_owned(),
            fingerprint: [19; 32],
            explicit: true,
            last_explicit_request_id: Some("66666666-7777-4888-8999-aaaaaaaaaaaa".to_owned()),
        };
        store
            .write_owner_record(identity, &host, true, Some(stop.clone()))
            .unwrap();
        let origin = seeddesk_core::clock::behaviour();
        let mut retry = OwnerReleaseRetry::default();

        let failed = attempt_owner_release(&mut retry, origin, || {
            durably_release_chat_owner_observed(&store, identity, &host, |store| {
                store.ensure_sidecars_durable_observed(|_| {
                    Err(anyhow::anyhow!("injected owner-release fence failure"))
                })
            })
        });
        assert!(matches!(
            failed,
            OwnerReleaseAttempt::Failed { report: true, ref error }
                if error.contains("injected owner-release fence failure")
        ));
        let visible = store.read_owner_record(identity).unwrap().unwrap();
        assert!(!visible.active);
        assert_eq!(visible.last_stop, Some(stop.clone()));

        let called_early = std::cell::Cell::new(false);
        assert_eq!(
            attempt_owner_release(
                &mut retry,
                origin + OWNER_RELEASE_RETRY_INITIAL - Duration::from_millis(1),
                || {
                    called_early.set(true);
                    Ok(())
                }
            ),
            OwnerReleaseAttempt::Waiting
        );
        assert!(!called_early.get());

        assert_eq!(
            attempt_owner_release(&mut retry, origin + OWNER_RELEASE_RETRY_INITIAL, || {
                durably_release_chat_owner(&store, identity, &host)
            }),
            OwnerReleaseAttempt::Released
        );
        let durable = store.read_owner_record(identity).unwrap().unwrap();
        assert!(!durable.active);
        assert_eq!(durable.last_stop, Some(stop));
    }
}
