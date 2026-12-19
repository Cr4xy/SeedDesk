//! Bounded, content-free interaction timing shared by clients and the recorder.
//!
//! This describes observations, not input routing or application policy. Clients
//! batch locally; the broker supplies the application identity and folds the
//! same fixed shape into interval and session records.

use serde::{Deserialize, Serialize};

// Leaves headroom for Wayland header/alignment inside the 4096-byte message limit.
pub const MAX_INTERACTION_BYTES: usize = 4_000;
pub const INTERACTION_BUCKETS: usize = 18;
pub const MAX_DURATION_US: u64 = 86_400_000_000;
const MAX_BATCH_COUNT: u64 = 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InteractionKind {
    TextSelection,
}

impl InteractionKind {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::TextSelection => "text_selection",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InteractionView {
    Conversation,
    Editor,
    Document,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InteractionContext {
    pub build_id: String,
    pub observed_unix_ms: u64,
    pub view: InteractionView,
    pub logical_width: u32,
    pub logical_height: u32,
    pub scale_percent: u32,
    /// Fastest entered output; zero explicitly means unknown.
    pub refresh_millihertz: u32,
    /// Model entries (messages for a conversation), not bytes or text.
    pub items: u32,
    /// Background work was active when this update was received.
    pub updating: bool,
}

impl InteractionContext {
    #[must_use]
    pub fn valid(&self) -> bool {
        let build = self
            .build_id
            .strip_suffix("-fault")
            .unwrap_or(&self.build_id);
        let hash = build.strip_suffix("-dirty").unwrap_or(build);
        hash.len() == 40
            && hash
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            && self.observed_unix_ms <= 32_503_680_000_000
            && (1..=65_536).contains(&self.logical_width)
            && (1..=65_536).contains(&self.logical_height)
            && (1..=1_600).contains(&self.scale_percent)
            && self.refresh_millihertz <= 1_000_000
            && self.items <= 10_000_000
    }
}

#[derive(Clone, Copy, Debug)]
#[repr(usize)]
pub enum InteractionTiming {
    Processing,
    Paint,
    FirstInputToSubmit,
    LatestInputToSubmit,
    FirstInputToPresent,
    LatestInputToPresent,
    SubmitToPresent,
    FeedbackDelivery,
    CallbackWait,
    PendingAge,
    PresentationGap,
    TurnGap,
    BackgroundWork,
}

impl InteractionTiming {
    pub const ALL: [Self; 13] = [
        Self::Processing,
        Self::Paint,
        Self::FirstInputToSubmit,
        Self::LatestInputToSubmit,
        Self::FirstInputToPresent,
        Self::LatestInputToPresent,
        Self::SubmitToPresent,
        Self::FeedbackDelivery,
        Self::CallbackWait,
        Self::PendingAge,
        Self::PresentationGap,
        Self::TurnGap,
        Self::BackgroundWork,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Processing => "processing",
            Self::Paint => "paint",
            Self::FirstInputToSubmit => "first_input_to_submit",
            Self::LatestInputToSubmit => "latest_input_to_submit",
            Self::FirstInputToPresent => "first_input_to_present",
            Self::LatestInputToPresent => "latest_input_to_present",
            Self::SubmitToPresent => "submit_to_present",
            Self::FeedbackDelivery => "feedback_delivery",
            Self::CallbackWait => "callback_wait",
            Self::PendingAge => "pending_age",
            Self::PresentationGap => "presentation_gap",
            Self::TurnGap => "turn_gap",
            Self::BackgroundWork => "background_work",
        }
    }
}

#[derive(Clone, Copy, Debug)]
#[repr(usize)]
pub enum InteractionCounter {
    Motions,
    CoalescedMotions,
    ChangedUpdates,
    Submitted,
    Presented,
    Discarded,
    FeedbackUnavailable,
    InvalidClock,
    AbandonedUpdates,
    DurationClamped,
}

impl InteractionCounter {
    pub const ALL: [Self; 10] = [
        Self::Motions,
        Self::CoalescedMotions,
        Self::ChangedUpdates,
        Self::Submitted,
        Self::Presented,
        Self::Discarded,
        Self::FeedbackUnavailable,
        Self::InvalidClock,
        Self::AbandonedUpdates,
        Self::DurationClamped,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Motions => "motions",
            Self::CoalescedMotions => "coalesced_motions",
            Self::ChangedUpdates => "changed_updates",
            Self::Submitted => "submitted",
            Self::Presented => "presented",
            Self::Discarded => "discarded",
            Self::FeedbackUnavailable => "feedback_unavailable",
            Self::InvalidClock => "invalid_clock",
            Self::AbandonedUpdates => "abandoned_updates",
            Self::DurationClamped => "duration_clamped",
        }
    }
}

/// Upper bounds are 250us, 500us, 1ms, ... 16.384s; the last bucket
/// contains all larger durations. Exact maxima survive bucket saturation.
#[must_use]
pub fn interaction_bucket(microseconds: u64) -> usize {
    (0..INTERACTION_BUCKETS - 1)
        .find(|index| microseconds <= (250_u64 << index))
        .unwrap_or(INTERACTION_BUCKETS - 1)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InteractionDistribution {
    pub count: u64,
    pub total_us: u64,
    pub max_us: u64,
    pub histogram: [u64; INTERACTION_BUCKETS],
    pub worst: InteractionContext,
}

impl InteractionDistribution {
    fn valid_batch(&self) -> bool {
        self.count > 0
            && self.count <= MAX_BATCH_COUNT
            && self.max_us <= MAX_DURATION_US
            && self.total_us >= self.max_us
            && self.total_us <= self.max_us.saturating_mul(self.count)
            && self
                .histogram
                .iter()
                .try_fold(0_u64, |sum, n| sum.checked_add(*n))
                == Some(self.count)
            && self.histogram[interaction_bucket(self.max_us)] > 0
            && self.histogram[interaction_bucket(self.max_us) + 1..]
                .iter()
                .all(|n| *n == 0)
            && self.worst.valid()
            && self.feasible_total()
    }

    fn feasible_total(&self) -> bool {
        let mut minimum = 0_u64;
        let mut maximum = 0_u64;
        for (index, count) in self.histogram.iter().enumerate() {
            let lower = if index == 0 {
                0
            } else {
                (250_u64 << (index - 1)) + 1
            };
            let upper = if index == INTERACTION_BUCKETS - 1 {
                self.max_us
            } else {
                (250_u64 << index).min(self.max_us)
            };
            minimum = minimum.saturating_add(lower.saturating_mul(*count));
            maximum = maximum.saturating_add(upper.saturating_mul(*count));
            if index == interaction_bucket(self.max_us) {
                // At least one observation must equal the stated maximum.
                minimum = minimum.saturating_add(self.max_us.saturating_sub(lower));
            }
        }
        (minimum..=maximum).contains(&self.total_us)
    }

    fn merge(&mut self, other: &Self) {
        self.count = self.count.saturating_add(other.count);
        self.total_us = self.total_us.saturating_add(other.total_us);
        for (slot, added) in self.histogram.iter_mut().zip(other.histogram) {
            *slot = slot.saturating_add(added);
        }
        if other.max_us > self.max_us {
            self.max_us = other.max_us;
            self.worst.clone_from(&other.worst);
        }
    }
}

/// Fixed arrays keep both allocation and cardinality independent of content.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InteractionBatch {
    pub kind: InteractionKind,
    pub timings: [Option<InteractionDistribution>; InteractionTiming::ALL.len()],
    pub counters: [u64; InteractionCounter::ALL.len()],
}

impl Default for InteractionBatch {
    fn default() -> Self {
        Self {
            kind: InteractionKind::TextSelection,
            timings: Default::default(),
            counters: [0; InteractionCounter::ALL.len()],
        }
    }
}

impl InteractionBatch {
    pub fn count(&mut self, counter: InteractionCounter, amount: u64) {
        let slot = &mut self.counters[counter as usize];
        *slot = slot.saturating_add(amount);
    }

    pub fn record(
        &mut self,
        timing: InteractionTiming,
        duration_us: u64,
        context: &InteractionContext,
    ) {
        if duration_us > MAX_DURATION_US {
            self.count(InteractionCounter::DurationClamped, 1);
        }
        let duration_us = duration_us.min(MAX_DURATION_US);
        let slot = self.timings[timing as usize].get_or_insert_with(|| InteractionDistribution {
            count: 0,
            total_us: 0,
            max_us: duration_us,
            histogram: [0; INTERACTION_BUCKETS],
            worst: context.clone(),
        });
        slot.count = slot.count.saturating_add(1);
        slot.total_us = slot.total_us.saturating_add(duration_us);
        slot.histogram[interaction_bucket(duration_us)] =
            slot.histogram[interaction_bucket(duration_us)].saturating_add(1);
        if duration_us > slot.max_us {
            slot.max_us = duration_us;
            slot.worst.clone_from(context);
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.timings.iter().all(Option::is_none) && self.counters.iter().all(|n| *n == 0)
    }

    #[must_use]
    pub fn valid_batch(&self) -> bool {
        !self.is_empty()
            && self.counters.iter().all(|n| *n <= MAX_BATCH_COUNT)
            && self
                .timings
                .iter()
                .flatten()
                .all(InteractionDistribution::valid_batch)
    }

    pub fn merge(&mut self, other: &Self) {
        for (slot, added) in self.counters.iter_mut().zip(other.counters) {
            *slot = slot.saturating_add(added);
        }
        for (slot, added) in self.timings.iter_mut().zip(&other.timings) {
            if let Some(added) = added {
                match slot {
                    Some(slot) => slot.merge(added),
                    None => *slot = Some(added.clone()),
                }
            }
        }
    }

    #[must_use]
    pub fn encode(&self) -> Option<Vec<u8>> {
        if !self.valid_batch() {
            return None;
        }
        let bytes = serde_json::to_vec(self).ok()?;
        (bytes.len() <= MAX_INTERACTION_BYTES).then_some(bytes)
    }

    /// Drain one reporting interval as independently mergeable requests. One
    /// populated timing per request keeps even the largest legal numeric values
    /// below Wayland's message limit. Counters travel exactly once.
    #[must_use]
    pub fn encode_requests(&self) -> Option<Vec<Vec<u8>>> {
        if !self.valid_batch() {
            return None;
        }
        let mut requests = Vec::with_capacity(InteractionTiming::ALL.len());
        let mut part = Self {
            kind: self.kind,
            counters: self.counters,
            ..Default::default()
        };
        for (index, timing) in self.timings.iter().enumerate() {
            if let Some(timing) = timing {
                part.timings[index] = Some(timing.clone());
                requests.push(part.encode()?);
                part.timings[index] = None;
                part.counters.fill(0);
            }
        }
        if !part.is_empty() {
            requests.push(part.encode()?);
        }
        Some(requests)
    }

    #[must_use]
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > MAX_INTERACTION_BYTES {
            return None;
        }
        let batch: Self = serde_json::from_slice(bytes).ok()?;
        batch.valid_batch().then_some(batch)
    }

    #[must_use]
    pub fn report(&self) -> InteractionReport {
        InteractionReport {
            timings: InteractionTiming::ALL
                .into_iter()
                .filter_map(|timing| {
                    self.timings[timing as usize]
                        .clone()
                        .map(|sample| (timing.name().to_owned(), sample))
                })
                .collect(),
            counters: InteractionCounter::ALL
                .into_iter()
                .filter_map(|counter| {
                    let count = self.counters[counter as usize];
                    (count > 0).then(|| (counter.name().to_owned(), count))
                })
                .collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InteractionReport {
    pub timings: std::collections::BTreeMap<String, InteractionDistribution>,
    pub counters: std::collections::BTreeMap<String, u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn context() -> InteractionContext {
        InteractionContext {
            build_id: "a".repeat(40),
            observed_unix_ms: 1_788_000_000_000,
            view: InteractionView::Conversation,
            logical_width: 1920,
            logical_height: 1046,
            scale_percent: 200,
            refresh_millihertz: 144_000,
            items: 512,
            updating: true,
        }
    }

    #[test]
    fn interaction_wire_and_merge_preserve_distributions_and_worst_context() {
        let mut first = InteractionBatch::default();
        first.record(InteractionTiming::FirstInputToPresent, 500_000, &context());
        first.count(InteractionCounter::Motions, 30);
        let mut second = InteractionBatch::default();
        let mut small = context();
        small.items = 8;
        second.record(InteractionTiming::FirstInputToPresent, 1_000, &small);
        first.merge(&second);
        assert_eq!(
            InteractionBatch::decode(&first.encode().unwrap()),
            Some(first.clone())
        );
        let report = first.report();
        let timing = &report.timings["first_input_to_present"];
        assert_eq!(
            (timing.count, timing.total_us, timing.max_us),
            (2, 501_000, 500_000)
        );
        assert_eq!(timing.worst.items, 512);
        assert_eq!(timing.histogram.iter().sum::<u64>(), 2);
    }

    #[test]
    fn interaction_wire_refuses_content_unknown_fields_and_invalid_totals() {
        let mut batch = InteractionBatch::default();
        batch.record(InteractionTiming::Processing, 100, &context());
        let mut value = serde_json::to_value(&batch).unwrap();
        value["title"] = "private content".into();
        assert!(InteractionBatch::decode(&serde_json::to_vec(&value).unwrap()).is_none());
        let timing = batch.timings[0].as_mut().unwrap();
        timing.worst.build_id = "private content".into();
        assert!(batch.encode().is_none());
        let timing = batch.timings[0].as_mut().unwrap();
        timing.worst = context();
        timing.histogram[0] = u64::MAX;
        assert!(batch.encode().is_none());
        assert!(InteractionBatch::decode(&vec![0; MAX_INTERACTION_BYTES + 1]).is_none());
    }

    #[test]
    fn interaction_wire_bounds_full_payload_and_accepts_exact_fault_builds() {
        let mut context = context();
        context.build_id.push_str("-dirty-fault");
        let mut batch = InteractionBatch::default();
        for timing in InteractionTiming::ALL {
            for duration in [0, 249, 250, 251, 500, 501, 1_000, 500_000, MAX_DURATION_US] {
                batch.record(timing, duration, &context);
            }
        }
        for counter in InteractionCounter::ALL {
            batch.count(counter, MAX_BATCH_COUNT);
        }
        // A single JSON batch exceeded the actual transport limit and killed
        // the frontend during a real drag. Exercise the production splitter.
        assert!(serde_json::to_vec(&batch).unwrap().len() > 4096);
        assert!(batch.encode().is_none());
        let requests = batch.encode_requests().unwrap();
        assert_eq!(requests.len(), InteractionTiming::ALL.len());
        let mut received = InteractionBatch::default();
        for encoded in requests {
            assert!(12 + encoded.len().next_multiple_of(4) <= 4096);
            received.merge(&InteractionBatch::decode(&encoded).unwrap());
        }
        assert_eq!(received, batch);
        let mut counters_only = InteractionBatch::default();
        counters_only.count(InteractionCounter::Discarded, 1);
        assert_eq!(counters_only.encode_requests().unwrap().len(), 1);
    }

    #[test]
    fn interaction_total_includes_an_observation_equal_to_the_maximum() {
        let mut batch = InteractionBatch::default();
        batch.record(InteractionTiming::Processing, 251, &context());
        batch.record(InteractionTiming::Processing, 500, &context());
        assert!(batch.valid_batch());
        batch.timings[0].as_mut().unwrap().total_us = 600;
        assert!(!batch.valid_batch());
    }
}
