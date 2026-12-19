//! Content-free provenance at the physical source and broker routing boundaries.
//! No observer changes scheduling or waits for its consumer.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;

use crate::desktop_observation::{
    ObservedInput, ObservedInputEvent, ObservedInputGeneration, ObservedInputKind,
    ObservedInputProgress, ObservedInputWatermark, MAX_OBSERVED_INPUT_DEVICES,
    MAX_OBSERVED_INPUT_EVENTS,
};

#[derive(Default)]
pub(crate) struct InputSource {
    devices: HashMap<String, SourceDevice>,
    incarnation: u64,
    epoch: u64,
    serial: u64,
}

struct SourceDevice {
    incarnation: u64,
    kernel_device: Option<u64>,
    kernel_input_id: Option<u64>,
    serial: u64,
}

/// Use the retained inputN parent syspath, never reusable /sys/dev/char or eventN paths.
pub(super) fn kernel_input_id(syspath: &Path) -> Option<u64> {
    let number = |value: &str, prefix: &str| {
        let digits = value.strip_prefix(prefix)?;
        (!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| digits.parse::<u64>().ok())
            .flatten()
    };
    number(syspath.file_name()?.to_str()?, "event")?;
    number(syspath.parent()?.file_name()?.to_str()?, "input")
}

impl InputSource {
    pub(crate) fn added(
        &mut self,
        epoch: u64,
        id: &str,
        kernel_device: Option<u64>,
        kernel_input_id: Option<u64>,
    ) -> ObservedInputEvent {
        self.incarnation = self
            .incarnation
            .checked_add(1)
            .expect("input incarnation exhausted");
        self.devices.insert(
            id.to_owned(),
            SourceDevice {
                incarnation: self.incarnation,
                kernel_device,
                kernel_input_id,
                serial: 0,
            },
        );
        self.event(epoch, id, None, ObservedInputKind::DeviceAdded)
            .unwrap()
    }

    pub(crate) fn removed(&mut self, epoch: u64, id: &str) -> Option<ObservedInputEvent> {
        let event = self.event(epoch, id, None, ObservedInputKind::DeviceRemoved);
        self.devices.remove(id);
        event
    }

    pub(crate) fn event(
        &mut self,
        epoch: u64,
        id: &str,
        source_micros: Option<u64>,
        kind: ObservedInputKind,
    ) -> Option<ObservedInputEvent> {
        let device = self.devices.get_mut(id)?;
        device.serial = device
            .serial
            .checked_add(1)
            .expect("input device serial exhausted");
        if epoch != self.epoch {
            assert!(epoch > self.epoch, "input source epoch moved backwards");
            self.epoch = epoch;
            self.serial = 0;
        }
        self.serial = self
            .serial
            .checked_add(1)
            .expect("input source serial exhausted");
        Some(ObservedInputEvent {
            source_epoch: epoch,
            serial: self.serial,
            device_incarnation: device.incarnation,
            device_serial: device.serial,
            kernel_device: device.kernel_device,
            kernel_input_id: device.kernel_input_id,
            source_micros,
            kind,
        })
    }
}

#[derive(Clone)]
struct Pending {
    progress: ObservedInputProgress,
    generation_request: Option<u64>,
    motion_queued: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Dependency {
    Routing(u64),
    MotionRouting,
    DeferredGeneration,
    Generation(u64),
    Failed,
}

/// The broker alone owns completion. Source admission, transport replies and
/// drawing never call a completion method on its behalf.
#[derive(Default)]
pub(crate) struct InputConsumption {
    epoch: u64,
    last_received: u64,
    settled: u64,
    broken: bool,
    truncated: bool,
    generation_request: u64,
    records: VecDeque<Pending>,
    devices: HashMap<u64, (Option<u64>, Option<u64>, u64)>,
    latest: BTreeMap<u64, Pending>,
    removed: VecDeque<Pending>,
    // Completion custody is independent of diagnostic history. All coalesced
    // motion shares one earliest hole; synchronous routing and generation add
    // one current dependency each. No entry is allocated per mouse report.
    pending: BTreeMap<Dependency, u64>,
}

impl InputConsumption {
    /// Returns a local serial only for a valid observation. Invalid diagnostic
    /// metadata never stops ordinary input from being routed.
    pub(crate) fn receive(&mut self, event: ObservedInputEvent) -> Option<u64> {
        if event.source_epoch == 0
            || event.serial == 0
            || event.device_incarnation == 0
            || event.device_serial == 0
        {
            self.broken = true;
            return None;
        }
        if event.source_epoch < self.epoch {
            return None;
        }
        if event.source_epoch > self.epoch {
            self.epoch = event.source_epoch;
            self.last_received = 0;
            self.settled = 0;
            self.broken = false;
            self.truncated = false;
            self.records.clear();
            self.latest.clear();
            self.removed.clear();
            self.pending.clear();
            // Devices can remain allocated until libinput's removal events
            // following suspension. Their incarnation does not become new.
        }
        if event.serial != self.last_received + 1 {
            self.broken = true;
            return None;
        }
        self.last_received = event.serial;
        match event.kind {
            ObservedInputKind::DeviceAdded => {
                if self
                    .devices
                    .insert(
                        event.device_incarnation,
                        (
                            event.kernel_device,
                            event.kernel_input_id,
                            event.device_serial,
                        ),
                    )
                    .is_some()
                    || event.device_serial != 1
                {
                    self.broken = true;
                    return None;
                }
            }
            _ => {
                let Some((device, input_id, serial)) =
                    self.devices.get_mut(&event.device_incarnation)
                else {
                    self.broken = true;
                    return None;
                };
                if *device != event.kernel_device
                    || *input_id != event.kernel_input_id
                    || event.device_serial != *serial + 1
                {
                    self.broken = true;
                    return None;
                }
                *serial = event.device_serial;
                if event.kind == ObservedInputKind::DeviceRemoved {
                    self.devices.remove(&event.device_incarnation);
                }
            }
        }
        self.owe(Dependency::Routing(event.serial), event.serial);
        if self.records.len() == MAX_OBSERVED_INPUT_EVENTS {
            self.records.pop_front();
            self.truncated = true;
        }
        let record = Pending {
            progress: ObservedInputProgress {
                event,
                broker_routed: false,
                generation: ObservedInputGeneration::Pending,
            },
            generation_request: None,
            motion_queued: false,
        };
        match event.kind {
            ObservedInputKind::DeviceAdded if self.latest.len() < MAX_OBSERVED_INPUT_DEVICES => {
                self.latest.insert(event.device_incarnation, record.clone());
            }
            ObservedInputKind::DeviceRemoved => {
                if self.latest.remove(&event.device_incarnation).is_some() {
                    if self.removed.len() == MAX_OBSERVED_INPUT_DEVICES {
                        self.removed.pop_front();
                    }
                    self.removed.push_back(record.clone());
                }
            }
            _ => {
                if let Some(latest) = self.latest.get_mut(&event.device_incarnation) {
                    *latest = record.clone();
                }
            }
        }
        self.records.push_back(record);
        Some(event.serial)
    }

    pub(crate) fn routed(&mut self, serial: u64, generation: ObservedInputGeneration) {
        let Some(first) = self.pending.remove(&Dependency::Routing(serial)) else {
            return;
        };
        match generation {
            ObservedInputGeneration::Pending => self.owe(Dependency::DeferredGeneration, first),
            ObservedInputGeneration::Failed => self.owe(Dependency::Failed, first),
            _ => {}
        }
        for record in self
            .records
            .iter_mut()
            .chain(self.latest.values_mut())
            .chain(self.removed.iter_mut())
            .filter(|record| record.progress.event.serial == serial)
        {
            // A duplicate receipt cannot turn a failed response into success.
            if record.progress.broker_routed {
                continue;
            }
            record.progress.broker_routed = true;
            record.progress.generation = generation;
        }
        self.advance();
    }

    /// Keep replaceable motion under the broker's existing coalesced batch.
    /// Power-policy consumption bypasses that batch and calls `routed` directly.
    pub(crate) fn queue_motion(&mut self, serial: u64) {
        if let Some(first) = self.pending.remove(&Dependency::Routing(serial)) {
            self.owe(Dependency::MotionRouting, first);
            for record in self
                .records
                .iter_mut()
                .chain(self.latest.values_mut())
                .chain(self.removed.iter_mut())
            {
                if record.progress.event.serial == serial {
                    record.motion_queued = true;
                }
            }
        }
    }

    pub(crate) fn routed_motion(&mut self, generation_required: bool) {
        if let Some(first) = self.pending.remove(&Dependency::MotionRouting) {
            if generation_required {
                self.owe(Dependency::DeferredGeneration, first);
            }
        }
        for record in self
            .records
            .iter_mut()
            .chain(self.latest.values_mut())
            .chain(self.removed.iter_mut())
        {
            if record.motion_queued
                && !record.progress.broker_routed
                && record.progress.event.kind == ObservedInputKind::PointerMotion
            {
                record.progress.broker_routed = true;
                record.progress.generation = if generation_required {
                    ObservedInputGeneration::Pending
                } else {
                    ObservedInputGeneration::NotRequired
                };
            }
        }
        self.advance();
    }

    /// Reserves the exact deferred motion batch before its synchronous protocol
    /// round trip. A different request, an early reply, or another epoch cannot
    /// finish it. The desktop worker validates its own response before return.
    pub(crate) fn begin_generation(&mut self) -> (u64, u64) {
        self.generation_request = self
            .generation_request
            .checked_add(1)
            .expect("input request exhausted");
        if let Some(first) = self.pending.remove(&Dependency::DeferredGeneration) {
            self.owe(Dependency::Generation(self.generation_request), first);
        }
        for record in self
            .records
            .iter_mut()
            .chain(self.latest.values_mut())
            .chain(self.removed.iter_mut())
        {
            if record.progress.broker_routed
                && record.progress.generation == ObservedInputGeneration::Pending
                && record.generation_request.is_none()
            {
                record.generation_request = Some(self.generation_request);
            }
        }
        (self.epoch, self.generation_request)
    }

    pub(crate) fn finish_generation(&mut self, request: (u64, u64), applied: bool) {
        if request.0 != self.epoch {
            return;
        }
        let Some(first) = self.pending.remove(&Dependency::Generation(request.1)) else {
            return;
        };
        if !applied {
            self.owe(Dependency::Failed, first);
        }
        for record in self
            .records
            .iter_mut()
            .chain(self.latest.values_mut())
            .chain(self.removed.iter_mut())
        {
            if record.generation_request == Some(request.1)
                && record.progress.broker_routed
                && record.progress.generation == ObservedInputGeneration::Pending
            {
                record.progress.generation = if applied {
                    ObservedInputGeneration::Applied
                } else {
                    ObservedInputGeneration::Failed
                };
            }
        }
        self.advance();
    }

    fn owe(&mut self, dependency: Dependency, first: u64) {
        self.pending
            .entry(dependency)
            .and_modify(|old| *old = (*old).min(first))
            .or_insert(first);
    }

    fn advance(&mut self) {
        if !self.broken {
            self.settled = self
                .pending
                .values()
                .copied()
                .min()
                .map_or(self.last_received, |first| first - 1);
        }
    }

    pub(crate) fn watermark(&self) -> Option<ObservedInputWatermark> {
        (!self.broken && self.settled != 0).then_some(ObservedInputWatermark {
            source_epoch: self.epoch,
            serial: self.settled,
        })
    }

    pub(crate) fn observation(&self) -> Option<ObservedInput> {
        (self.epoch != 0).then(|| ObservedInput {
            source_epoch: self.epoch,
            ordered: !self.broken,
            history_truncated: self.truncated,
            events: self
                .records
                .iter()
                .map(|record| record.progress.clone())
                .collect(),
            devices: self
                .latest
                .values()
                .chain(self.removed.iter())
                .map(|record| record.progress.clone())
                .collect(),
            settled: self.watermark(),
        })
    }
}
