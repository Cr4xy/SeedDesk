//! Resource-owner facts and declarations for focus-scoped keyboard delivery.
//! Approval, shortcut semantics and presentation remain generation policy.
use super::*;

pub const MAX_KEYBOARD_DELIVERY_REQUESTS: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyboardDeliveryProtocol {
    ShortcutsInhibit,
    XwaylandGrab,
}

/// A launch is the owner when known. An unmanaged connection is its own owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyboardDeliveryOwner {
    pub instance: Option<DesktopApplicationInstance>,
    pub connection: u64,
}
impl KeyboardDeliveryOwner {
    pub fn same_owner(self, other: Self) -> bool {
        match (self.instance, other.instance) {
            (Some(a), Some(b)) => a == b,
            (None, None) => self.connection != 0 && self.connection == other.connection,
            _ => false,
        }
    }
}

/// One live protocol object. Its surface/seat handles never cross this wire.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyboardDeliveryRequest {
    pub id: u64,
    pub owner: KeyboardDeliveryOwner,
    pub window: u64,
    pub protocol: KeyboardDeliveryProtocol,
    /// Actual physical-seat focus, not a client's retained activation state.
    pub focused: bool,
    /// Mapped, presented and free of a competing keyboard grab/control context.
    pub available: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyboardDeliveryRelease {
    pub owner: KeyboardDeliveryOwner,
    pub activity_serial: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyboardDeliveryState {
    pub requests: Vec<KeyboardDeliveryRequest>,
    pub active: Option<u64>,
    /// A revocation fence, including answers already in flight to a worker.
    pub epoch: u64,
    /// Retired by explicit release even while stopped; independent of the input thread's activity
    /// counter, which may include buffered events.
    pub approval_epoch: u64,
    pub last_release: Option<KeyboardDeliveryRelease>,
}

/// Evaluated only against physical device modifiers, never an emulated seat.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyboardReleaseChord {
    pub code: u32,
    pub modifiers: ShortcutModifiers,
}
impl KeyboardReleaseChord {
    pub fn matches(self, code: u32, modifiers: ShortcutModifiers) -> bool {
        self.code == code && self.modifiers == modifiers
    }
    pub fn validate(self) -> Result<()> {
        if self.code == 0 || self.code >= 768 || self.modifiers == ShortcutModifiers::default() {
            bail!("keyboard release needs a bounded modified physical key");
        }
        if matches!(self.code, 29 | 97 | 42 | 54 | 56 | 100 | 125 | 126)
            || PermanentShortcut::matching(self.modifiers, self.code).is_some()
        {
            bail!("keyboard release must preserve resource-owner escapes and modifier keys");
        }
        Ok(())
    }
}

/// A generation's approval for one exact request in one resource-owner epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyboardDeliveryLease {
    pub request: u64,
    pub epoch: u64,
    pub keyboard_epoch: u64,
    pub authorization_serial: u64,
    pub authorization_epoch: u64,
    pub release: KeyboardReleaseChord,
}

pub fn validate_keyboard_delivery(state: &DesktopState) -> Result<()> {
    let facts = &state.keyboard_delivery_state;
    if facts.requests.len() > MAX_KEYBOARD_DELIVERY_REQUESTS {
        bail!("too many keyboard delivery requests");
    }
    let mut ids = BTreeSet::new();
    for request in &facts.requests {
        if request.id == 0 || !ids.insert(request.id) || request.owner.connection == 0 {
            bail!("invalid keyboard delivery request identity");
        }
        if !state.windows.iter().any(|window| {
            window.id == request.window
                && window.application_instance == request.owner.instance
                && window.client_connection == request.owner.connection
        }) {
            bail!("keyboard delivery request has no matching canonical owner");
        }
    }
    if facts.active.is_some_and(|id| !ids.contains(&id)) {
        bail!("active keyboard delivery has no live request");
    }
    let Some(lease) = state.keyboard_delivery else {
        return Ok(());
    };
    lease.release.validate()?;
    if lease.request == 0
        || lease.epoch != facts.epoch
        || lease.keyboard_epoch != state.keyboard.epoch
        || lease.authorization_serial == 0
        || lease.authorization_epoch != facts.approval_epoch
        || lease.authorization_serial > state.activity.serial
        || state.power.lock_required
        || state.appearance.lock_screen
        || state.appearance.scene_plane == ScenePlane::Exclusive
    {
        bail!("keyboard delivery approval is stale or protected");
    }
    let request = facts
        .requests
        .iter()
        .find(|r| r.id == lease.request)
        .context("keyboard delivery approval has no live request")?;
    if !request.available || !request.focused || state.focused_window != Some(request.window) {
        bail!("keyboard delivery approval must name the focused available request");
    }
    Ok(())
}

#[cfg(test)]
#[path = "keyboard_delivery_tests.rs"]
mod tests;
