//! Continuous UI operation observations. Fixed identities and bounded numbers
//! only; the authenticated recorder supplies the application identity.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use super::interactions::{interaction_bucket, INTERACTION_BUCKETS, MAX_DURATION_US};

pub const MAX_OPERATION_BYTES: usize = 4_000;
const MAX_BATCH_COUNT: u64 = 10_000_000;

macro_rules! operations {
    ($($variant:ident => $name:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        #[repr(usize)]
        pub enum Operation { $($variant),+ }
        impl Operation {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];
            #[must_use]
            pub const fn name(self) -> &'static str {
                match self { $(Self::$variant => $name),+ }
            }
        }
    };
}

operations! {
    UiTurn => "ui_turn",
    ActiveTurn => "active_turn",
    Dispatch => "dispatch",
    DispatchWait => "dispatch_wait",
    WaylandIo => "wayland_io",
    Key => "key",
    KeyRepeat => "key_repeat",
    KeyRelease => "key_release",
    Modifiers => "modifiers",
    PointerFrame => "pointer_frame",
    PointerMotion => "pointer_motion",
    PointerButton => "pointer_button",
    PointerScroll => "pointer_scroll",
    PointerFocus => "pointer_focus",
    HostPoll => "host_poll",
    SharedChatPoll => "shared_chat_poll",
    TranscriptIngest => "transcript_ingest",
    TranscriptApply => "transcript_apply",
    TranscriptRestore => "transcript_restore",
    ChatDiscovery => "chat_discovery",
    ChatPublication => "chat_publication",
    WorkspaceManagerPoll => "workspace_manager_poll",
    DialogReconcile => "dialog_reconcile",
    ClipboardDropPoll => "clipboard_drop_poll",
    DraftPoll => "draft_poll",
    ThumbnailPoll => "thumbnail_poll",
    SettingsUsagePoll => "settings_usage_poll",
    StoragePoll => "storage_poll",
    RestartPoll => "restart_poll",
    ChangedFilesPoll => "changed_files_poll",
    Animation => "animation",
    VmScreenPoll => "vm_screen_poll",
    AuxiliaryReap => "auxiliary_reap",
    PerformanceFlush => "performance_flush",
    GraphicsCheck => "graphics_check",
    Hover => "hover",
    HitTest => "hit_test",
    ChatSwitch => "chat_switch",
    Draw => "draw",
    TrayDraw => "tray_draw",
    WindowMenu => "window_menu",
    Appearance => "appearance",
    AttentionPublication => "attention_publication",
    ChangedFilesQueue => "changed_files_queue",
    ChangedFilesRange => "changed_files_range",
    ChangedFilesFiles => "changed_files_files",
    ChangedFilesAuthors => "changed_files_authors",
    FilesystemCompletion => "filesystem_completion",
    ScreenReader => "screen_reader",
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationView {
    #[default]
    Conversation,
    Picker,
    Settings,
    Manager,
    Review,
    VmScreen,
    Wishlist,
}

/// Copied at operation entry without allocating or inspecting content.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationContext {
    pub view: OperationView,
    pub logical_width: u32,
    pub logical_height: u32,
    pub scale_percent: u32,
    /// Zero means no entered display supplied a refresh rate.
    pub refresh_millihertz: u32,
    pub chats: u32,
    pub items: u32,
    pub updating: bool,
    /// Process-local UI turn ordinal, never a chat or process identity.
    pub turn: u64,
}

impl OperationContext {
    fn valid(&self) -> bool {
        self.logical_width <= 65_536
            && self.logical_height <= 65_536
            && self.scale_percent <= 1_600
            && self.refresh_millihertz <= 1_000_000
            && self.chats <= 10_000_000
            && self.items <= 10_000_000
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationSample {
    pub build_id: String,
    pub started_unix_us: u64,
    /// CLOCK_MONOTONIC start; comparable within a host boot.
    pub started_monotonic_us: u64,
    pub elapsed_us: u64,
    /// None means the thread clock could not be read at both boundaries.
    pub cpu_us: Option<u64>,
    pub context: OperationContext,
    /// Number of entries consumed by this invocation, when supplied.
    pub work_units: Option<u32>,
}

impl OperationSample {
    fn valid(&self) -> bool {
        let build = self
            .build_id
            .strip_suffix("-fault")
            .unwrap_or(&self.build_id);
        let hash = build.strip_suffix("-dirty").unwrap_or(build);
        hash.len() == 40
            && hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && self.started_unix_us <= 32_503_680_000_000_000
            && self.elapsed_us <= MAX_DURATION_US
            && self.cpu_us.is_none_or(|cpu| cpu <= MAX_DURATION_US)
            && self.work_units.is_none_or(|count| count <= 10_000_000)
            && self.context.valid()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationDistribution {
    pub count: u64,
    pub total_us: u64,
    pub max_us: u64,
    pub histogram: [u64; INTERACTION_BUCKETS],
    pub cpu_count: u64,
    pub cpu_total_us: u64,
    /// Wall denominator for exactly the samples whose CPU clock was available.
    pub cpu_wall_us: u64,
    pub work_units: u64,
    pub work_count: u64,
    pub clamped: u64,
    pub worst: OperationSample,
}

impl OperationDistribution {
    #[must_use]
    pub fn new(sample: OperationSample) -> Self {
        let mut distribution = Self {
            count: 0,
            total_us: 0,
            max_us: 0,
            histogram: [0; INTERACTION_BUCKETS],
            cpu_count: 0,
            cpu_total_us: 0,
            cpu_wall_us: 0,
            work_units: 0,
            work_count: 0,
            clamped: 0,
            worst: sample.clone(),
        };
        distribution.record(sample);
        distribution
    }

    pub fn record(&mut self, mut sample: OperationSample) {
        if sample.elapsed_us > MAX_DURATION_US || sample.cpu_us.is_some_and(|n| n > MAX_DURATION_US)
        {
            self.clamped = self.clamped.saturating_add(1);
        }
        sample.elapsed_us = sample.elapsed_us.min(MAX_DURATION_US);
        sample.cpu_us = sample.cpu_us.map(|n| n.min(MAX_DURATION_US));
        self.count = self.count.saturating_add(1);
        self.total_us = self.total_us.saturating_add(sample.elapsed_us);
        let bucket = interaction_bucket(sample.elapsed_us);
        self.histogram[bucket] = self.histogram[bucket].saturating_add(1);
        if let Some(cpu) = sample.cpu_us {
            self.cpu_count = self.cpu_count.saturating_add(1);
            self.cpu_total_us = self.cpu_total_us.saturating_add(cpu);
            self.cpu_wall_us = self.cpu_wall_us.saturating_add(sample.elapsed_us);
        }
        if let Some(units) = sample.work_units {
            self.work_count = self.work_count.saturating_add(1);
            self.work_units = self.work_units.saturating_add(u64::from(units));
        }
        if self.count == 1 || sample.elapsed_us > self.max_us {
            self.max_us = sample.elapsed_us;
            self.worst = sample;
        }
    }

    #[must_use]
    pub fn valid_batch(&self) -> bool {
        self.count > 0
            && self.count <= MAX_BATCH_COUNT
            && self.worst.valid()
            && self.worst.elapsed_us == self.max_us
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
            && self.cpu_count <= self.count
            && self.cpu_wall_us <= self.total_us
            && self.cpu_wall_us <= self.max_us.saturating_mul(self.cpu_count)
            && self.cpu_total_us <= MAX_DURATION_US.saturating_mul(self.cpu_count)
            && self.work_count <= self.count
            && self.work_units <= 10_000_000 * self.work_count
            && self.clamped <= self.count
            && match self.worst.cpu_us {
                Some(cpu) => {
                    self.cpu_count > 0
                        && self.cpu_total_us >= cpu
                        && self.cpu_wall_us >= self.max_us
                }
                None => self.cpu_count < self.count,
            }
            && match self.worst.work_units {
                Some(units) => self.work_count > 0 && self.work_units >= u64::from(units),
                None => self.work_count < self.count,
            }
            && self.feasible_total()
    }

    fn feasible_total(&self) -> bool {
        let mut low = 0_u64;
        let mut high = 0_u64;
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
            low = low.saturating_add(lower.saturating_mul(*count));
            high = high.saturating_add(upper.saturating_mul(*count));
            if index == interaction_bucket(self.max_us) {
                low = low.saturating_add(self.max_us.saturating_sub(lower));
            }
        }
        (low..=high).contains(&self.total_us)
    }

    pub fn merge(&mut self, other: &Self) {
        self.count = self.count.saturating_add(other.count);
        self.total_us = self.total_us.saturating_add(other.total_us);
        self.cpu_count = self.cpu_count.saturating_add(other.cpu_count);
        self.cpu_total_us = self.cpu_total_us.saturating_add(other.cpu_total_us);
        self.cpu_wall_us = self.cpu_wall_us.saturating_add(other.cpu_wall_us);
        self.work_count = self.work_count.saturating_add(other.work_count);
        self.work_units = self.work_units.saturating_add(other.work_units);
        self.clamped = self.clamped.saturating_add(other.clamped);
        for (slot, added) in self.histogram.iter_mut().zip(other.histogram) {
            *slot = slot.saturating_add(added);
        }
        if other.max_us > self.max_us {
            self.max_us = other.max_us;
            self.worst.clone_from(&other.worst);
        }
    }
}

/// One operation per request stays beneath Wayland's actual message limit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationBatch {
    pub operation: Operation,
    pub timing: OperationDistribution,
}

impl OperationBatch {
    #[must_use]
    pub fn encode(&self) -> Option<Vec<u8>> {
        if !self.timing.valid_batch() {
            return None;
        }
        let bytes = serde_json::to_vec(self).ok()?;
        (bytes.len() <= MAX_OPERATION_BYTES).then_some(bytes)
    }

    #[must_use]
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > MAX_OPERATION_BYTES {
            return None;
        }
        let batch: Self = serde_json::from_slice(bytes).ok()?;
        batch.timing.valid_batch().then_some(batch)
    }
}

/// Fixed array independent of the number of views, chats or source builds.
#[derive(Clone, Debug)]
pub struct Operations(pub [Option<OperationDistribution>; Operation::ALL.len()]);

impl Default for Operations {
    fn default() -> Self {
        Self(std::array::from_fn(|_| None))
    }
}

impl Operations {
    pub fn merge_batch(&mut self, batch: &OperationBatch) {
        let slot = &mut self.0[batch.operation as usize];
        match slot {
            Some(existing) => existing.merge(&batch.timing),
            None => *slot = Some(batch.timing.clone()),
        }
    }

    pub fn merge(&mut self, other: &Self) {
        for operation in Operation::ALL {
            if let Some(timing) = &other.0[*operation as usize] {
                self.merge_batch(&OperationBatch {
                    operation: *operation,
                    timing: timing.clone(),
                });
            }
        }
    }

    #[must_use]
    pub fn report(&self) -> BTreeMap<String, Option<OperationDistribution>> {
        Operation::ALL
            .iter()
            .map(|op| (op.name().to_owned(), self.0[*op as usize].clone()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn sample(elapsed_us: u64) -> OperationSample {
        OperationSample {
            build_id: "a".repeat(40),
            started_unix_us: 1_788_000_000_000_001,
            started_monotonic_us: 100_001,
            elapsed_us,
            cpu_us: Some(elapsed_us / 2),
            context: OperationContext {
                items: 512,
                ..Default::default()
            },
            work_units: Some(20),
        }
    }

    #[test]
    fn changed_files_phases_round_trip_as_fixed_content_free_operations() {
        let mut received = Operations::default();
        for (operation, name) in [
            (Operation::ChangedFilesQueue, "changed_files_queue"),
            (Operation::ChangedFilesRange, "changed_files_range"),
            (Operation::ChangedFilesFiles, "changed_files_files"),
            (Operation::ChangedFilesAuthors, "changed_files_authors"),
        ] {
            let batch = OperationBatch {
                operation,
                timing: OperationDistribution::new(sample(2_000)),
            };
            let bytes = batch.encode().unwrap();
            let decoded = OperationBatch::decode(&bytes).unwrap();
            assert_eq!(decoded, batch);
            assert_eq!(serde_json::to_value(operation).unwrap(), name);
            assert_eq!(operation.name(), name);
            received.merge_batch(&decoded);
            for key in ["path", "chat", "commit"] {
                let mut with_content = serde_json::to_value(&batch).unwrap();
                with_content[key] = serde_json::json!("private");
                assert!(
                    OperationBatch::decode(&serde_json::to_vec(&with_content).unwrap()).is_none()
                );
            }
        }
        let report = received.report();
        for name in [
            "changed_files_queue",
            "changed_files_range",
            "changed_files_files",
            "changed_files_authors",
        ] {
            assert_eq!(report[name].as_ref().unwrap().count, 1);
        }
        assert!(report["changed_files_poll"].is_none());
    }

    #[test]
    fn disk_completions_and_screen_reader_descriptions_are_fixed_operations() {
        let mut received = Operations::default();
        for (operation, name) in [
            (Operation::FilesystemCompletion, "filesystem_completion"),
            (Operation::ScreenReader, "screen_reader"),
        ] {
            let batch = OperationBatch {
                operation,
                timing: OperationDistribution::new(sample(300_000)),
            };
            let decoded = OperationBatch::decode(&batch.encode().unwrap()).unwrap();
            assert_eq!(decoded, batch);
            assert_eq!(serde_json::to_value(operation).unwrap(), name);
            assert_eq!(operation.name(), name);
            received.merge_batch(&decoded);
        }
        let report = received.report();
        assert_eq!(report["filesystem_completion"].as_ref().unwrap().count, 1);
        assert_eq!(report["screen_reader"].as_ref().unwrap().count, 1);
        assert!(report["hit_test"].is_none());
    }

    #[test]
    fn operation_payload_is_closed_and_rejects_impossible_aggregates() {
        let batch = OperationBatch {
            operation: Operation::TranscriptApply,
            timing: OperationDistribution::new(sample(500_000)),
        };
        let bytes = batch.encode().unwrap();
        assert_eq!(OperationBatch::decode(&bytes), Some(batch.clone()));
        for (key, value) in [
            ("operation", serde_json::json!("private label")),
            ("text", serde_json::json!("payload")),
        ] {
            let mut value_with_content = serde_json::to_value(&batch).unwrap();
            value_with_content[key] = value;
            assert!(
                OperationBatch::decode(&serde_json::to_vec(&value_with_content).unwrap()).is_none()
            );
        }
        let mut bad = batch.clone();
        bad.timing.worst.build_id = "/private/path".to_owned();
        assert!(bad.encode().is_none());
        bad = batch.clone();
        bad.timing.histogram[0] = u64::MAX;
        assert!(bad.encode().is_none());
        bad = batch.clone();
        bad.timing.total_us -= 1;
        assert!(bad.encode().is_none());
        bad = batch.clone();
        bad.timing.cpu_count = 0;
        assert!(bad.encode().is_none());
        let mut value = serde_json::to_value(&batch).unwrap();
        value["timing"]["worst"]["context"]["chat_id"] = serde_json::json!("hidden");
        assert!(OperationBatch::decode(&serde_json::to_vec(&value).unwrap()).is_none());
        assert!(OperationBatch::decode(&vec![0; MAX_OPERATION_BYTES + 1]).is_none());
    }

    #[test]
    fn operation_wire_bounds_maxima_and_merge_preserves_original_worst_time() {
        for operation in Operation::ALL {
            let mut timing = OperationDistribution::new(sample(MAX_DURATION_US));
            let mut maximum = sample(MAX_DURATION_US);
            maximum.build_id.push_str("-dirty-fault");
            for _ in 1..100 {
                timing.record(maximum.clone());
            }
            let batch = OperationBatch {
                operation: *operation,
                timing,
            };
            let bytes = batch.encode().unwrap();
            assert!(12 + bytes.len().next_multiple_of(4) <= 4096);
        }
        let mut first = Operations::default();
        first.merge_batch(&OperationBatch {
            operation: Operation::TranscriptApply,
            timing: OperationDistribution::new(sample(500_000)),
        });
        let mut other = sample(1_000);
        other.started_unix_us += 60_000_000;
        other.context.items = 8;
        other.cpu_us = None;
        let mut second = Operations::default();
        second.merge_batch(&OperationBatch {
            operation: Operation::TranscriptApply,
            timing: OperationDistribution::new(other),
        });
        first.merge(&second);
        let report = first.report();
        let timing = report["transcript_apply"].as_ref().unwrap();
        assert_eq!(
            (timing.count, timing.total_us, timing.max_us),
            (2, 501_000, 500_000)
        );
        assert_eq!(timing.worst, sample(500_000));
        assert_eq!(timing.cpu_count, 1);
        assert_eq!(timing.cpu_wall_us, 500_000);
        assert!(report["draw"].is_none());
    }
}
