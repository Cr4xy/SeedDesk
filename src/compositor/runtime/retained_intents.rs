//! Original local input may survive asynchronous generation policy work, but
//! never its original expiry, generation birth, input epoch or one use.
use super::runtime_events::ResponseActivationEvidence;
use super::*;
use crate::desktop_protocol::DesktopIntentId;

const MAX_RETAINED_INTENTS: usize = 8;

#[derive(Default)]
pub(super) struct RetainedDesktopIntents {
    held: BTreeMap<DesktopIntentId, ResponseActivationEvidence>,
}

impl RetainedDesktopIntents {
    pub(super) fn discard(&mut self, id: DesktopIntentId) {
        self.held.remove(&id);
    }

    fn prune(&mut self, generation: &ObservedProcess, epoch: u64, unlocked: bool, now: Instant) {
        self.held
            .retain(|_, evidence| evidence.is_current(generation, epoch, unlocked, now));
    }

    pub(super) fn retain(
        &mut self,
        evidence: ResponseActivationEvidence,
        generation: &ObservedProcess,
        epoch: u64,
        unlocked: bool,
        now: Instant,
    ) -> Option<DesktopIntentId> {
        self.prune(generation, epoch, unlocked, now);
        if self.held.len() == MAX_RETAINED_INTENTS
            || !evidence.is_current(generation, epoch, unlocked, now)
        {
            return None;
        }
        let id = DesktopIntentId::allocate();
        if self.held.contains_key(&id) {
            return None;
        }
        self.held.insert(id, evidence);
        Some(id)
    }

    pub(super) fn take(
        &mut self,
        id: DesktopIntentId,
        generation: &ObservedProcess,
        epoch: u64,
        unlocked: bool,
        now: Instant,
    ) -> Option<ResponseActivationEvidence> {
        // Remove before validating so a refused redemption cannot be revived by a later unlock or
        // generation.
        let evidence = self.held.remove(&id);
        self.prune(generation, epoch, unlocked, now);
        evidence.filter(|evidence| evidence.is_current(generation, epoch, unlocked, now))
    }

    #[cfg(test)]
    pub(super) fn references(&self) -> Vec<DesktopIntentId> {
        self.held.keys().copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::super::runtime_events::{LocalShellInput, ResponseActivationContext};
    use super::*;

    fn actor() -> ObservedProcess {
        ObservedProcess {
            pid: 42,
            start_ticks: 100,
        }
    }

    fn evidence(now: Instant) -> ResponseActivationEvidence {
        ResponseActivationContext::capture(
            actor(),
            7,
            LocalShellInput::Pointer { sequence: 9 },
            now,
        )
        .into_evidence()
        .unwrap()
    }

    #[test]
    fn retained_intent_keeps_original_witness_and_is_exact_one_use() {
        let now = crate::clock::behaviour();
        let original = evidence(now);
        let mut pool = RetainedDesktopIntents::default();
        let id = pool.retain(original, &actor(), 7, true, now).unwrap();
        assert!(pool
            .take(DesktopIntentId::allocate(), &actor(), 7, true, now)
            .is_none());
        assert_eq!(pool.take(id, &actor(), 7, true, now), Some(original));
        assert!(pool.take(id, &actor(), 7, true, now).is_none());
        assert!(pool.references().is_empty());
    }

    #[test]
    fn retained_intent_never_renews_expiry_or_survives_protection_and_generation_changes() {
        let now = crate::clock::behaviour();
        for change in 0..5 {
            let original = evidence(now);
            let mut pool = RetainedDesktopIntents::default();
            // Retention itself happens later; the original deadline stays.
            let id = pool
                .retain(original, &actor(), 7, true, now + Duration::from_secs(2))
                .unwrap();
            let (mut generation, mut epoch, mut unlocked, mut later) = (actor(), 7, true, now);
            match change {
                0 => later += XDG_ACTIVATION_TOKEN_TTL,
                1 => epoch += 1,
                2 => unlocked = false,
                3 => generation.start_ticks += 1,
                _ => generation.pid += 1,
            }
            assert!(pool.take(id, &generation, epoch, unlocked, later).is_none());
            assert!(
                pool.take(id, &actor(), 7, true, now).is_none(),
                "refusal cannot revive"
            );
        }
        let mut pool = RetainedDesktopIntents::default();
        assert!(pool
            .retain(
                evidence(now),
                &actor(),
                7,
                true,
                now + XDG_ACTIVATION_TOKEN_TTL
            )
            .is_none());
    }

    #[test]
    fn retained_intent_capacity_and_expired_reclamation_need_no_idle_poll() {
        let now = crate::clock::behaviour();
        let mut pool = RetainedDesktopIntents::default();
        for _ in 0..MAX_RETAINED_INTENTS {
            assert!(pool.retain(evidence(now), &actor(), 7, true, now).is_some());
        }
        let held = pool.references();
        assert!(pool.retain(evidence(now), &actor(), 7, true, now).is_none());
        assert_eq!(pool.references(), held);
        let later = now + XDG_ACTIVATION_TOKEN_TTL;
        let next = pool
            .retain(evidence(later), &actor(), 7, true, later)
            .unwrap();
        assert_eq!(pool.references(), vec![next]);
        for old in held {
            assert!(pool.take(old, &actor(), 7, true, later).is_none());
        }
    }
}
