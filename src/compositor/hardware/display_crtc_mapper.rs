//! Connected inventory and scanout allocation have different lifetimes.
//! Deliberately disabling a connector releases its CRTC assignment, while
//! compatible working connectors keep theirs across every discovery event.

use super::*;
use smithay::reexports::drm::control::Device as ControlDevice;
use smithay_drm_extras::drm_scanner::CrtcMapper;

#[derive(Debug, Default)]
pub(in crate::compositor) struct DisplayCrtcMapper {
    // DRM handles lack Ord; raw connector u32 keys give a stable BTreeMap order.
    assignments: BTreeMap<u32, crtc::Handle>,
    disabled: BTreeSet<u32>,
    present: Option<BTreeSet<u32>>,
}

impl DisplayCrtcMapper {
    pub(in crate::compositor) fn connector_is_current(&self, connector: connector::Handle) -> bool {
        self.present
            .as_ref()
            .is_none_or(|present| present.contains(&u32::from(connector)))
    }

    pub(in crate::compositor) fn is_disabled(&self, connector: connector::Handle) -> bool {
        self.disabled.contains(&u32::from(connector))
    }
    pub(in crate::compositor) fn set_enabled(
        &mut self,
        connector: connector::Handle,
        enabled: bool,
    ) {
        let connector = u32::from(connector);
        if enabled {
            self.disabled.remove(&connector);
        } else {
            self.disabled.insert(connector);
            self.assignments.remove(&connector);
        }
    }
}

// ConnectorScanner retains old records when a connector object disappears
// from the kernel's resource list, as can happen with a removed MST port.
fn current_candidates<K: Ord, C>(
    candidates: BTreeMap<K, Vec<C>>,
    present: &BTreeSet<K>,
) -> BTreeMap<K, Vec<C>> {
    candidates
        .into_iter()
        .filter(|(connector, _)| present.contains(connector))
        .collect()
}

/// Keep compatible active bindings first. Only actual candidates may claim a
/// free controller, and a disabled/vanished connector reserves none. This pure
/// allocation step is also the deterministic capacity/reconnect test seam.
fn assign<K: Copy + Ord, C: Copy + PartialEq>(
    assignments: &mut BTreeMap<K, C>,
    candidates: &BTreeMap<K, Vec<C>>,
) {
    assignments.retain(|connector, crtc| {
        candidates
            .get(connector)
            .is_some_and(|allowed| allowed.contains(crtc))
    });
    let retained = assignments.keys().copied().collect::<BTreeSet<_>>();
    for connector in candidates.keys() {
        if assignments.contains_key(connector) {
            continue;
        }
        claim(
            *connector,
            assignments,
            candidates,
            &retained,
            &mut BTreeSet::new(),
        );
    }
}

/// Rearrange only new allocations when a constrained newcomer needs their
/// controller. Existing compatible scanout bindings stay fixed.
fn claim<K: Copy + Ord, C: Copy + PartialEq>(
    connector: K,
    assignments: &mut BTreeMap<K, C>,
    candidates: &BTreeMap<K, Vec<C>>,
    retained: &BTreeSet<K>,
    visited: &mut BTreeSet<K>,
) -> bool {
    if !visited.insert(connector) {
        return false;
    }
    for crtc in &candidates[&connector] {
        let owner = assignments
            .iter()
            .find_map(|(owner, assigned)| (*assigned == *crtc).then_some(*owner));
        if owner.is_none_or(|owner| {
            !retained.contains(&owner) && claim(owner, assignments, candidates, retained, visited)
        }) {
            assignments.insert(connector, *crtc);
            return true;
        }
    }
    false
}

impl CrtcMapper for DisplayCrtcMapper {
    fn map<'a>(
        &mut self,
        drm: &impl ControlDevice,
        connectors: impl Iterator<Item = &'a connector::Info> + Clone,
    ) {
        let connected = connectors
            .filter(|info| info.state() != connector::State::Disconnected)
            .collect::<Vec<_>>();
        self.disabled.retain(|handle| {
            connected
                .iter()
                .any(|info| u32::from(info.handle()) == *handle)
        });
        self.assignments.retain(|handle, _| {
            !self.disabled.contains(handle)
                && connected
                    .iter()
                    .any(|info| u32::from(info.handle()) == *handle)
        });
        let Ok(resources) = drm.resource_handles() else {
            // Failed enumeration is not proof a working controller vanished.
            self.present = None;
            return;
        };
        let present = resources
            .connectors()
            .iter()
            .map(|connector| u32::from(*connector))
            .collect::<BTreeSet<_>>();
        self.disabled.retain(|handle| present.contains(handle));
        let mut candidates = BTreeMap::new();
        for info in connected
            .iter()
            .filter(|info| !self.disabled.contains(&u32::from(info.handle())))
        {
            let connector = u32::from(info.handle());
            if info.state() == connector::State::Unknown {
                if let Some(current) = self.assignments.get(&connector) {
                    candidates.insert(connector, vec![*current]);
                }
                continue;
            }
            let mut allowed = Vec::new();
            let mut query_failed = false;
            for encoder in info.encoders() {
                let Ok(encoder) = drm.get_encoder(*encoder) else {
                    query_failed = true;
                    continue;
                };
                for crtc in resources.filter_crtcs(encoder.possible_crtcs()) {
                    if !allowed.contains(&crtc) {
                        allowed.push(crtc);
                    }
                }
            }
            // Prefer the controller the device is already using on initial
            // discovery, after proving it belongs to the real allowed set.
            if let Some(current) = info
                .current_encoder()
                .and_then(|encoder| drm.get_encoder(encoder).ok())
                .and_then(|encoder| encoder.crtc())
            {
                if let Some(index) = allowed.iter().position(|crtc| *crtc == current) {
                    allowed.swap(0, index);
                }
            }
            if query_failed {
                // A failed encoder query cannot retire an established output.
                if let Some(current) = self.assignments.get(&connector) {
                    if !allowed.contains(current) {
                        allowed.push(*current);
                    }
                }
            }
            candidates.insert(connector, allowed);
        }
        assign(
            &mut self.assignments,
            &current_candidates(candidates, &present),
        );
        self.present = Some(present);
    }

    fn crtc_for_connector(&self, connector: &connector::Handle) -> Option<crtc::Handle> {
        self.assignments.get(&u32::from(*connector)).copied()
    }
}

#[cfg(test)]
#[path = "display_crtc_mapper_tests.rs"]
mod tests;
