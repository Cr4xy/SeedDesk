//! Source and target lifetimes shared by shell touch and generation-origin keys.
//!
//! These contracts convey no physical user-intent authority. The broker owns
//! target leases; the generation owns which controls its shell regions contain.

use super::*;
use anyhow::ensure;

pub const MAX_SHELL_INPUT_REGIONS: usize = 128;
pub const MAX_VIRTUAL_KEY_SOURCES: usize = 32;
pub const MAX_EVDEV_KEY_CODE: u32 = 0x2ff;
/// The most text one insertion carries: a chosen character or emoji
/// sequence, never a document.
pub const MAX_INSERTED_TEXT_BYTES: usize = 256;

/// An input destination, never a request to change focus. Shell editable-field
/// identity and revision belong to the text-context contract, not this lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum KeyInputTarget {
    Generation,
    Window { window: u64, client_connection: u64 },
}

/// `epoch` retires on target, protection, session, or generation changes (including ABA window
/// switches); `keyboard_epoch` retires on keymap change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyInputLease {
    pub target: KeyInputTarget,
    pub epoch: u64,
    pub keyboard_epoch: u64,
}

impl KeyInputLease {
    pub fn validate(self) -> Result<()> {
        ensure!(
            self.epoch != 0 && self.keyboard_epoch != 0,
            "input target is no longer current"
        );
        if let KeyInputTarget::Window {
            window,
            client_connection,
        } = self.target
        {
            ensure!(
                window != 0 && client_connection != 0,
                "input target is unavailable"
            );
        }
        Ok(())
    }

    /// Equality alone must not authorize the uninitialized (zero-epoch) state.
    #[must_use]
    pub fn is_current(self, current: Option<Self>) -> bool {
        self.validate().is_ok() && current == Some(self)
    }
}

/// Broker-attested provenance for a normal generation key decision. Source is
/// mandatory on the request; translated symbols/modifiers convey no authority.
/// Remote identifies the existing live grant, never a physical source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum KeyInputSource {
    Physical,
    Virtual {
        source: u64,
        origin: VirtualKeyOrigin,
        target: KeyInputLease,
    },
    Remote {
        input: u64,
    },
}

impl KeyInputSource {
    pub fn validate(self) -> Result<()> {
        match self {
            Self::Physical => Ok(()),
            Self::Virtual {
                source,
                origin,
                target,
            } => {
                ensure!(source != 0, "virtual key decision has no source");
                origin.validate()?;
                target.validate()
            }
            Self::Remote { input } => {
                ensure!(input != 0, "remote key decision has no grant");
                Ok(())
            }
        }
    }
}

/// Current routing snapshot; delayed key callbacks retain their event-time snapshot and must not
/// overwrite this.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopInputRouting {
    pub keyboard_target: Option<KeyInputLease>,
    pub modifiers: ShortcutModifiers,
    pub level_three: bool,
    /// The built-in four-level keyboard cannot describe this active selector.
    /// This fact makes that limitation explicit without inventing extra labels.
    pub level_five: bool,
}

/// Broker releases holds on target expiry without affecting other sources; origin/lease stay bound
/// until `ReleaseVirtualKeys`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VirtualKeyInput {
    pub source: u64,
    pub origin: VirtualKeyOrigin,
    pub target: KeyInputLease,
    /// Linux evdev key code (not XKB +8 keycode).
    pub code: u32,
    pub state: ShortcutKeyState,
}

impl VirtualKeyInput {
    pub fn validate(self) -> Result<()> {
        self.origin.validate()?;
        ensure!(self.source != 0, "a virtual key needs an input source");
        ensure!(
            (1..=MAX_EVDEV_KEY_CODE).contains(&self.code),
            "invalid virtual key code"
        );
        self.target.validate()
    }
}

/// Mandatory provenance retained from the event which began this source.
/// Missing provenance never defaults to local authority. Remote input names
/// the existing broker grant, whose liveness and admissibility remain native.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum VirtualKeyOrigin {
    Local,
    Remote { input: u64 },
}

impl VirtualKeyOrigin {
    pub fn validate(self) -> Result<()> {
        if let Self::Remote { input } = self {
            ensure!(input != 0, "remote typing has no current grant");
        }
        Ok(())
    }
}

/// Captures are named by lifetime as well as region, so closing and reopening
/// a shell control cannot turn an old contact into input on its replacement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ShellInputTarget {
    Scene { epoch: u64 },
    Region { id: u64, epoch: u64 },
}

impl ShellInputTarget {
    pub fn validate(self) -> Result<()> {
        match self {
            Self::Scene { epoch } => ensure!(epoch != 0, "shell input lifetime is unavailable"),
            Self::Region { id, epoch } => {
                ensure!(id != 0 && epoch != 0, "shell input region is unavailable")
            }
        }
        Ok(())
    }
}

/// Non-overlapping logical regions; moving bounds preserves captured contacts, changing id/epoch
/// cancels them, and modal/lock isolation takes priority.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShellInputRegion {
    pub id: u64,
    pub epoch: u64,
    pub rectangle: Rect,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShellInputPolicy {
    pub regions: Vec<ShellInputRegion>,
}

impl ShellInputPolicy {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.regions.len() <= MAX_SHELL_INPUT_REGIONS,
            "too many shell input regions"
        );
        let mut ids = BTreeSet::new();
        for (index, region) in self.regions.iter().enumerate() {
            ShellInputTarget::Region {
                id: region.id,
                epoch: region.epoch,
            }
            .validate()?;
            ensure!(ids.insert(region.id), "duplicate shell input region");
            let rect = region.rectangle;
            ensure!(
                rect.width > 0
                    && rect.height > 0
                    && rect.x.checked_add(rect.width).is_some()
                    && rect.y.checked_add(rect.height).is_some(),
                "invalid shell input bounds"
            );
            for earlier in &self.regions[..index] {
                let other = earlier.rectangle;
                ensure!(
                    !(i64::from(rect.x) < i64::from(other.x) + i64::from(other.width)
                        && i64::from(other.x) < i64::from(rect.x) + i64::from(rect.width)
                        && i64::from(rect.y) < i64::from(other.y) + i64::from(other.height)
                        && i64::from(other.y) < i64::from(rect.y) + i64::from(rect.height)),
                    "shell input regions overlap"
                );
            }
        }
        Ok(())
    }

    /// Only for a new contact. Motion never calls hit testing to retarget it.
    #[must_use]
    pub fn target_at(&self, position: Point) -> Option<ShellInputTarget> {
        self.regions.iter().rev().find_map(|region| {
            // Avoid Rect::right/bottom arithmetic on an unvalidated policy.
            let rect = region.rectangle;
            (rect.width > 0
                && rect.height > 0
                && position.x >= f64::from(rect.x)
                && position.y >= f64::from(rect.y)
                && position.x < f64::from(rect.x) + f64::from(rect.width)
                && position.y < f64::from(rect.y) + f64::from(rect.height))
            .then_some(ShellInputTarget::Region {
                id: region.id,
                epoch: region.epoch,
            })
        })
    }

    #[must_use]
    pub fn retains(&self, target: ShellInputTarget) -> bool {
        match target {
            ShellInputTarget::Scene { .. } => false,
            ShellInputTarget::Region { id, epoch } => self
                .regions
                .iter()
                .any(|region| region.id == id && region.epoch == epoch),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputCancelReason {
    TargetChanged,
    DeviceRemoved,
    SessionSuspended,
    GenerationReplaced,
    ProtectionChanged,
    OutputChanged,
    LostContact,
}

/// `Cancel` is terminal and must never be adapted into a release-click; `Frame` flushes preceding
/// changes.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShellTouchEvent {
    pub device: u64,
    pub target: ShellInputTarget,
    pub time: InputTime,
    pub change: ShellTouchChange,
    /// The broker's number of this physical press, from the count
    /// `DesktopEvent::PointerButton`'s `press_sequence` uses; present only on
    /// a touch Down the broker received from a device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub press_sequence: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ShellTouchChange {
    Down {
        contact: i32,
        position: Point,
    },
    Motion {
        contact: i32,
        position: Point,
    },
    Up {
        contact: i32,
    },
    Cancel {
        contact: i32,
        reason: InputCancelReason,
    },
    Frame,
}

impl ShellTouchEvent {
    pub fn validate(self) -> Result<()> {
        ensure!(
            self.device != 0 && self.time.epoch != 0,
            "touch source is unavailable"
        );
        self.target.validate()?;
        let contact = match self.change {
            ShellTouchChange::Down { contact, position }
            | ShellTouchChange::Motion { contact, position } => {
                ensure!(
                    position.x.is_finite() && position.y.is_finite(),
                    "invalid touch position"
                );
                Some(contact)
            }
            ShellTouchChange::Up { contact } | ShellTouchChange::Cancel { contact, .. } => {
                Some(contact)
            }
            ShellTouchChange::Frame => None,
        };
        ensure!(
            contact.is_none_or(|contact| contact >= 0),
            "invalid touch contact"
        );
        Ok(())
    }
}

/// The outer DesktopAction adapter is added when both peers implement it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum InputRoutingAction {
    DescribeKeys {
        request: u64,
        codes: Vec<u32>,
    },
    VirtualKey {
        input: VirtualKeyInput,
    },
    ReleaseVirtualKeys {
        source: u64,
    },
    /// Inserts `text` into the keyboard-holding `target` via its input-method protocol when
    /// available, otherwise as character keys; conveys no physical intent and changes no focus.
    InsertText {
        text: String,
        target: KeyInputLease,
    },
}

impl InputRoutingAction {
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::DescribeKeys { request, codes } => {
                ensure!(*request != 0, "key descriptions need a request identity");
                validate_key_description_codes(codes)
            }
            Self::VirtualKey { input } => input.validate(),
            Self::ReleaseVirtualKeys { source } => {
                ensure!(*source != 0, "a virtual key release needs an input source");
                Ok(())
            }
            Self::InsertText { text, target } => {
                ensure!(
                    !text.is_empty() && text.len() <= MAX_INSERTED_TEXT_BYTES,
                    "inserted text must be between 1 and {MAX_INSERTED_TEXT_BYTES} bytes"
                );
                ensure!(
                    !text.chars().any(char::is_control),
                    "inserted text cannot hold control characters"
                );
                ensure!(
                    matches!(target.target, KeyInputTarget::Window { .. }),
                    "text is inserted only into a program's window"
                );
                target.validate()
            }
        }
    }
}

/// A real direct-input source; identities remain scoped to its input device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum DirectInputSource {
    Touch { device: u64, contact: i32 },
    Tablet { device: u64, tool: u64 },
}

impl DirectInputSource {
    pub fn validate(&self) -> Result<()> {
        match *self {
            Self::Touch { device, contact } => {
                ensure!(device != 0 && contact >= 0, "invalid direct touch source");
            }
            Self::Tablet { device, tool } => {
                ensure!(device != 0 && tool != 0, "invalid direct tablet source");
            }
        }
        Ok(())
    }
}

/// Additive input-event adapter. Only shell-captured contacts/tools reach the
/// generation. Native client payloads stay on their Wayland transport; a
/// content-free Down fact lets generation apply ordinary focus policy.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum InputRoutingEvent {
    /// An actual device lifetime ended, including when its last contact had
    /// already finished. It is cleanup news, never a new physical input/intent.
    DeviceRemoved {
        device: u64,
    },
    /// A real native-client Down, after physical-intent registration. This fact
    /// carries no synthetic pointer/key delivery and does not change capture.
    ClientContact {
        window: u64,
        client_connection: u64,
        source: DirectInputSource,
        time: InputTime,
    },
    /// Translated synthetic key event delivering each accepted source/code Press and owned explicit
    /// Release even while another source holds the logical key; grants no physical activity, user
    /// intent, or permanent shortcut.
    VirtualKey {
        source: u64,
        origin: VirtualKeyOrigin,
        target: KeyInputLease,
        key: KeyPress,
    },
    /// The source was explicitly ended or cancelled. This retires only its own
    /// bookkeeping; it is never an ordinary key release or activation gesture.
    VirtualSourceEnded {
        source: u64,
        origin: VirtualKeyOrigin,
        target: KeyInputLease,
    },
    KeyDescriptions {
        descriptions: KeyDescriptionsEvent,
    },
    Changed,
    Touch {
        input: ShellTouchEvent,
    },
    /// Position is desktop logical space after the broker's accepted output,
    /// orientation/mirror, active-area and aspect mapping; pressure is adjusted.
    /// Raw normalized sensor coordinates never reach this shell endpoint.
    Tablet {
        target: ShellInputTarget,
        input: Box<DesktopTabletEvent>,
    },
}

impl InputRoutingEvent {
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::DeviceRemoved { device } => {
                ensure!(*device != 0, "removed input device has no identity");
                Ok(())
            }
            Self::ClientContact {
                window,
                client_connection,
                source,
                time,
            } => {
                ensure!(
                    *window != 0 && *client_connection != 0 && time.epoch != 0,
                    "invalid native client contact"
                );
                source.validate()
            }
            Self::VirtualKey {
                source,
                origin,
                target,
                key,
            } => {
                VirtualKeyInput {
                    source: *source,
                    origin: *origin,
                    target: *target,
                    code: key.evdev_code,
                    state: key.state,
                }
                .validate()?;
                ensure!(
                    target.target == KeyInputTarget::Generation
                        && !key.broker_owned
                        && key.text.is_none_or(|text| !text.is_control()),
                    "invalid generation virtual key"
                );
                Ok(())
            }
            Self::VirtualSourceEnded {
                source,
                origin,
                target,
            } => {
                ensure!(*source != 0, "invalid ended virtual source");
                origin.validate()?;
                target.validate()
            }
            Self::KeyDescriptions { descriptions } => descriptions.validate(),
            Self::Changed => Ok(()),
            Self::Touch { input } => input.validate(),
            Self::Tablet { target, input } => {
                target.validate()?;
                input.validate()
            }
        }
    }
}

#[cfg(test)]
#[path = "input_routing_tests.rs"]
mod tests;
