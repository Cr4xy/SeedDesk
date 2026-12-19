//! Hardware metadata sampled at discovery, topology, resume and transaction
//! boundaries. Nothing here runs in composition or enables a KMS feature.

use super::*;
use crate::desktop_protocol::{
    DisplayHardwareCapabilities, DisplayHardwareFact as Fact, DisplayMonitorIdentity,
    DisplayMonitorUnknownReason, DisplayPropertyEnum, DisplayPropertyRange, DisplayVrrSupport,
    PhysicalDisplayInfo,
};
use smithay::backend::drm::VrrSupport;
use smithay::reexports::drm::control::{property, Device, ResourceHandle};

/// Failed enumeration cannot prove absence: even one unreadable property name
/// could have been the name being sought. Known entries still remain usable.
#[derive(Default)]
struct Properties {
    entries: BTreeMap<String, (property::ValueType, u64)>,
    complete: bool,
}

impl Properties {
    fn read(device: &impl Device, object: impl ResourceHandle) -> Self {
        let Ok(properties) = device.get_properties(object) else {
            return Self::default();
        };
        let mut result = Self {
            complete: true,
            ..Self::default()
        };
        for (handle, value) in properties {
            match device.get_property(handle) {
                Ok(info) => {
                    result.entries.insert(
                        info.name().to_string_lossy().into_owned(),
                        (info.value_type(), value),
                    );
                }
                Err(_) => result.complete = false,
            }
        }
        result
    }

    fn fact<T>(
        &self,
        name: &str,
        parse: impl FnOnce(&property::ValueType, u64) -> Option<T>,
    ) -> Fact<T> {
        match self.entries.get(name) {
            Some((kind, raw)) => {
                parse(kind, *raw).map_or(Fact::QueryFailed, |value| Fact::Known { value })
            }
            None if self.complete => Fact::Absent,
            None => Fact::QueryFailed,
        }
    }

    fn blob(&self, name: &str) -> Fact<bool> {
        self.fact(name, |kind, _| {
            matches!(kind, property::ValueType::Blob).then_some(true)
        })
    }

    fn boolean(&self, name: &str) -> Fact<bool> {
        self.fact(name, |kind, raw| {
            (matches!(
                kind,
                property::ValueType::Boolean | property::ValueType::UnsignedRange(0, 1)
            ) && raw <= 1)
                .then_some(raw == 1)
        })
    }

    fn size(&self, name: &str) -> Fact<u32> {
        self.fact(name, |kind, raw| match kind {
            property::ValueType::UnsignedRange(minimum, maximum)
                if (*minimum..=*maximum).contains(&raw) =>
            {
                u32::try_from(raw).ok()
            }
            _ => None,
        })
    }

    fn range(&self, name: &str) -> Fact<DisplayPropertyRange> {
        self.fact(name, |kind, current| match kind {
            property::ValueType::UnsignedRange(minimum, maximum)
                if (*minimum..=*maximum).contains(&current) =>
            {
                Some(DisplayPropertyRange {
                    minimum: *minimum,
                    maximum: *maximum,
                    current,
                })
            }
            _ => None,
        })
    }

    fn enumeration(&self, name: &str) -> Fact<DisplayPropertyEnum> {
        self.fact(name, |kind, current| match kind {
            property::ValueType::Enum(values) => {
                let mut values = values
                    .values()
                    .1
                    .iter()
                    .map(|value| (value.value(), value.name().to_string_lossy().into_owned()))
                    .collect::<Vec<_>>();
                values.sort();
                (!values.is_empty()
                    && values.len() <= 256
                    && values.iter().any(|(raw, _)| *raw == current)
                    && values.iter().all(|(_, name)| {
                        !name.is_empty() && name.len() <= 32 && !name.chars().any(char::is_control)
                    })
                    && values.windows(2).all(|pair| pair[0].0 < pair[1].0))
                .then_some(DisplayPropertyEnum { current, values })
            }
            _ => None,
        })
    }

    fn monitor(&self, device: &impl Device) -> DisplayMonitorIdentity {
        let unknown = |reason| DisplayMonitorIdentity::Unknown { reason };
        match self.fact("EDID", |kind, raw| {
            matches!(kind, property::ValueType::Blob).then_some(raw)
        }) {
            Fact::Known { value: 0 } | Fact::Absent => {
                unknown(DisplayMonitorUnknownReason::Missing)
            }
            Fact::Known { value } => match device.get_property_blob(value) {
                Ok(bytes) => DisplayMonitorIdentity::from_edid(&bytes),
                Err(_) => unknown(DisplayMonitorUnknownReason::QueryFailed),
            },
            Fact::QueryFailed => unknown(DisplayMonitorUnknownReason::QueryFailed),
        }
    }
}

pub(in crate::compositor) fn query_display_hardware(
    device: &impl Device,
    connector: connector::Handle,
    crtc: crtc::Handle,
    managed: &ManagedOutput,
) -> (DisplayMonitorIdentity, DisplayHardwareCapabilities) {
    let connection = Properties::read(device, connector);
    let controller = Properties::read(device, crtc);
    let vrr_capable = connection.boolean("vrr_capable");
    let vrr = match (&vrr_capable, controller.boolean("VRR_ENABLED")) {
        (Fact::QueryFailed, _) | (_, Fact::QueryFailed) => Fact::QueryFailed,
        (Fact::Absent, _) | (_, Fact::Absent) => Fact::Absent,
        _ => managed.with_compositor(|compositor| match compositor.vrr_supported(connector) {
            Ok(support) => Fact::Known {
                value: match support {
                    VrrSupport::NotSupported => DisplayVrrSupport::Unsupported,
                    VrrSupport::Supported => DisplayVrrSupport::Advertised,
                    VrrSupport::RequiresModeset => DisplayVrrSupport::RequiresModeset,
                },
            },
            Err(_) => Fact::QueryFailed,
        }),
    };
    (
        connection.monitor(device),
        DisplayHardwareCapabilities {
            gamma_lut_size: controller.size("GAMMA_LUT_SIZE"),
            degamma_lut_size: controller.size("DEGAMMA_LUT_SIZE"),
            ctm: controller.blob("CTM"),
            hdr_output_metadata: connection.blob("HDR_OUTPUT_METADATA"),
            colorspace: connection.enumeration("Colorspace"),
            max_bpc: connection.range("max bpc"),
            vrr_capable,
            vrr,
        },
    )
}

/// A connected connector has useful facts while disabled, but owns no CRTC
/// whose gamma/CTM/VRR state could honestly be reported as its capabilities.
pub(in crate::compositor) fn query_disabled_display_hardware(
    device: &impl Device,
    connector: connector::Handle,
) -> (DisplayMonitorIdentity, DisplayHardwareCapabilities) {
    let connection = Properties::read(device, connector);
    (
        connection.monitor(device),
        DisplayHardwareCapabilities {
            gamma_lut_size: Fact::QueryFailed,
            degamma_lut_size: Fact::QueryFailed,
            ctm: Fact::QueryFailed,
            hdr_output_metadata: connection.blob("HDR_OUTPUT_METADATA"),
            colorspace: connection.enumeration("Colorspace"),
            max_bpc: connection.range("max bpc"),
            vrr_capable: connection.boolean("vrr_capable"),
            vrr: Fact::QueryFailed,
        },
    )
}

/// Cached discovery facts. The lifetime is held only by the output's existing
/// frame owner, so there is no second incarnation value that can go stale.
pub(in crate::compositor) struct PhysicalDisplayMetadata {
    capability_revision: u64,
    monitor: DisplayMonitorIdentity,
    capabilities: DisplayHardwareCapabilities,
}

impl SurfaceRuntime {
    /// The existing frame lifetime fences release, reconfiguration and output
    /// reconstruction. Read it here so every owner of that lifetime (including
    /// power protection) fences physical operations through the same primitive.
    pub(in crate::compositor) fn physical_info(&self) -> Option<PhysicalDisplayInfo> {
        self.physical.as_ref().map(|physical| PhysicalDisplayInfo {
            incarnation: self.frame_observation.observe().incarnation,
            capability_revision: physical.capability_revision,
            monitor: physical.monitor.clone(),
            capabilities: physical.capabilities.clone(),
        })
    }

    /// Whether Smithay reports this connector can switch adaptive sync
    /// without a modeset. A connector needing one is never switched.
    pub(in crate::compositor) fn adaptive_sync_advertised(&self) -> bool {
        self.physical.as_ref().is_some_and(|physical| {
            physical.capabilities.vrr
                == Fact::Known {
                    value: DisplayVrrSupport::Advertised,
                }
        })
    }

    pub(in crate::compositor) fn update_physical_info(
        &mut self,
        monitor: DisplayMonitorIdentity,
        capabilities: DisplayHardwareCapabilities,
    ) {
        let Some(physical) = &mut self.physical else {
            return;
        };
        if physical.monitor != monitor || physical.capabilities != capabilities {
            let monitor_changed = physical.monitor != monitor;
            physical.monitor = monitor;
            physical.capabilities = capabilities;
            physical.capability_revision = physical
                .capability_revision
                .checked_add(1)
                .expect("physical capability revisions exhausted");
            if monitor_changed {
                self.frame_observation.invalidate();
            }
        }
    }
}

/// Initial revision. A virtual display's deterministic facts can be replaced
/// through the same update path as a newly queried physical device.
pub(in crate::compositor) fn physical_display_info(
    monitor: DisplayMonitorIdentity,
    capabilities: DisplayHardwareCapabilities,
) -> PhysicalDisplayMetadata {
    PhysicalDisplayMetadata {
        capability_revision: 1,
        monitor,
        capabilities,
    }
}

#[cfg(test)]
pub(in crate::compositor) fn virtual_physical_display_info() -> PhysicalDisplayMetadata {
    physical_display_info(
        DisplayMonitorIdentity::Unknown {
            reason: DisplayMonitorUnknownReason::Virtual,
        },
        DisplayHardwareCapabilities {
            gamma_lut_size: Fact::Absent,
            degamma_lut_size: Fact::Absent,
            ctm: Fact::Absent,
            hdr_output_metadata: Fact::Absent,
            colorspace: Fact::Absent,
            max_bpc: Fact::Absent,
            vrr_capable: Fact::Absent,
            vrr: Fact::Absent,
        },
    )
}

#[cfg(test)]
#[path = "display_capabilities_tests.rs"]
mod tests;
