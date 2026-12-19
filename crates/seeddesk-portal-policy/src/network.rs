//! Retained NetworkMonitor subscriptions; callers supply one current snapshot.
use seeddesk_core::desktop_protocol::DesktopAction;
use seeddesk_portal_contract::network::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Pending subscription IDs survive generation replacement with the ordinary
/// opaque state. Each snapshot is only three optional public facts, never a
/// connection name, address, device or other user content.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subscriptions(BTreeMap<u64, Snapshot>);

impl Subscriptions {
    pub fn valid(&self) -> bool {
        self.0
            .iter()
            .all(|(request, snapshot)| *request != 0 && snapshot.valid())
    }

    pub fn changed(&self, snapshot: &Snapshot) -> bool {
        let snapshot = *snapshot;
        self.0.values().any(|previous| *previous != snapshot)
    }

    pub fn subscribe(
        &mut self,
        request: u64,
        body: &[u8],
        descriptor: bool,
        snapshot: &Snapshot,
    ) -> DesktopAction {
        let valid = !descriptor
            && serde_json::from_slice::<Subscribe>(body)
                .is_ok_and(|call| call.service == SERVICE && call.version == RELAY_VERSION);
        // Do not cap subscriptions here; the broker enforces the stream budget.
        if !valid || request == 0 {
            return DesktopAction::AnswerDesktopServiceRequest {
                request,
                body: br#"{"error":"The network status subscription was refused."}"#.to_vec(),
            };
        }
        let snapshot = *snapshot;
        self.0.insert(request, snapshot);
        event(request, snapshot)
    }

    /// Called on the desktop's existing clock event. Reading this in-memory
    /// status does not ask NM anything. Only changed public facts are relayed.
    pub fn poll(&mut self, snapshot: &Snapshot) -> Vec<DesktopAction> {
        let snapshot = *snapshot;
        self.0
            .iter_mut()
            .filter_map(|(request, previous)| {
                if *previous == snapshot {
                    return None;
                }
                *previous = snapshot;
                Some(event(*request, snapshot))
            })
            .collect()
    }

    /// Re-acknowledge only an ID carried by this generation's migrated state.
    /// A fresh snapshot proves the current service handled the restoration.
    pub fn restored(&mut self, request: u64, snapshot: &Snapshot) -> DesktopAction {
        let Some(previous) = self.0.get_mut(&request) else {
            return DesktopAction::None;
        };
        let snapshot = *snapshot;
        *previous = snapshot;
        event(request, snapshot)
    }

    pub fn closed(&mut self, request: u64) {
        self.0.remove(&request);
    }
}

fn event(request: u64, snapshot: Snapshot) -> DesktopAction {
    DesktopAction::EstablishDesktopServiceSubscription {
        request,
        body: serde_json::to_vec(&Update {
            version: RELAY_VERSION,
            snapshot,
        })
        .expect("network snapshot contains only scalar facts"),
    }
}
