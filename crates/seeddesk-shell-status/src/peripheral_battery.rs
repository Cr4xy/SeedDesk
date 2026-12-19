//! Attention for charge BlueZ reports, with no timers, writes, or device actions; notices are
//! acknowledged when drained (not queued) so recovery or lost readings cancel undelivered ones.
//! Brief disconnects retain bounded suppression memory so sleeping peripherals do not re-announce
//! on reconnect.

use std::collections::{BTreeMap, BTreeSet};

use super::BluetoothStatus;

/// Far beyond a personal desktop's peripherals. Old disconnected entries are
/// evicted first; active entries never evict each other and cause repeat notices.
const MAX_TRACKED_DEVICES: usize = 128;
const LOW_PERCENT: u8 = 20;
const CRITICAL_PERCENT: u8 = 5;
const LOW_RECOVERY_PERCENT: u8 = 25;
const CRITICAL_RECOVERY_PERCENT: u8 = 8;

/// One currently connected BlueZ Device1, including an explicitly unknown charge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceBattery {
    /// The exact object path, never an alias shared by several devices.
    pub device_id: String,
    pub name: Option<String>,
    pub percentage: Option<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatteryLevel {
    Low,
    Critical,
}

/// Content ready for the existing shell notification path. It grants no action
/// authority over the device and makes no claim about remaining operating time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeripheralBatteryNotice {
    pub device_id: String,
    pub name: Option<String>,
    pub level: BatteryLevel,
    pub percentage: u8,
}

impl PeripheralBatteryNotice {
    pub fn text(&self) -> (String, String) {
        // SeedDesk's own words first, so a long name cannot push them out of
        // view. The name is already shown on one line and bounded.
        let summary = match (self.level, self.name.as_deref()) {
            (BatteryLevel::Low, Some(name)) => format!("Battery low: “{name}”"),
            (BatteryLevel::Critical, Some(name)) => format!("Battery very low: “{name}”"),
            (BatteryLevel::Low, None) => "Bluetooth device battery is low".to_owned(),
            (BatteryLevel::Critical, None) => "Bluetooth device battery is very low".to_owned(),
        };
        (
            summary,
            format!(
                "{}% charge reported. Recharge or replace the device's battery.",
                self.percentage
            ),
        )
    }
}

#[derive(Debug, Default)]
struct Remembered {
    low_sent: bool,
    critical_sent: bool,
    last_seen: u64,
    pending: Option<PeripheralBatteryNotice>,
}

#[derive(Debug, Default)]
pub struct Policy {
    devices: BTreeMap<String, Remembered>,
    observation: u64,
    has_pending: bool,
}

impl Policy {
    pub fn observe(&mut self, status: &BluetoothStatus) {
        // Pending content belongs only to this complete authoritative snapshot.
        // Unknown charge never rearms a warning or preserves stale content.
        self.invalidate();
        if !status.checked || !status.service {
            return;
        }
        self.observation = self.observation.saturating_add(1);
        let live: BTreeSet<&str> = status
            .connected_devices
            .iter()
            .map(|d| d.device_id.as_str())
            .collect();
        for device in &status.connected_devices {
            let Some(percentage) = device.percentage.filter(|p| *p <= 100) else {
                continue;
            };
            if !self.devices.contains_key(&device.device_id)
                && self.devices.len() >= MAX_TRACKED_DEVICES
            {
                let oldest = self
                    .devices
                    .iter()
                    .filter(|(id, _)| !live.contains(id.as_str()))
                    .min_by_key(|(_, remembered)| remembered.last_seen)
                    .map(|(id, _)| id.clone());
                let Some(oldest) = oldest else { continue };
                self.devices.remove(&oldest);
            }
            let remembered = self.devices.entry(device.device_id.clone()).or_default();
            remembered.last_seen = self.observation;
            if percentage >= LOW_RECOVERY_PERCENT {
                remembered.low_sent = false;
            }
            if percentage >= CRITICAL_RECOVERY_PERCENT {
                remembered.critical_sent = false;
            }
            let level = if percentage <= CRITICAL_PERCENT && !remembered.critical_sent {
                Some(BatteryLevel::Critical)
            } else if percentage <= LOW_PERCENT && !remembered.low_sent {
                Some(BatteryLevel::Low)
            } else {
                None
            };
            remembered.pending = level.map(|level| PeripheralBatteryNotice {
                device_id: device.device_id.clone(),
                name: device.name.clone(),
                level,
                percentage,
            });
            self.has_pending |= remembered.pending.is_some();
        }
    }

    pub fn invalidate(&mut self) {
        self.has_pending = false;
        for device in self.devices.values_mut() {
            device.pending = None;
        }
    }

    pub fn take_notices(&mut self) -> Vec<PeripheralBatteryNotice> {
        // Most desktop events have no new provider content. They do no walk
        // over remembered devices and allocate no notice storage.
        if !self.has_pending {
            return Vec::new();
        }
        self.has_pending = false;
        self.devices
            .values_mut()
            .filter_map(|device| {
                let notice = device.pending.take()?;
                device.low_sent = true;
                if notice.level == BatteryLevel::Critical {
                    device.critical_sent = true;
                }
                Some(notice)
            })
            .collect()
    }
}

#[cfg(test)]
#[path = "peripheral_battery_tests.rs"]
mod tests;
