//! Generation keyboard-capture consent state; modal priority and effect dispatch stay with the runtime.
use seeddesk_core::desktop_protocol::{
    KeyboardDeliveryLease, KeyboardDeliveryOwner, KeyboardDeliveryRequest, KeyboardReleaseChord,
    MAX_KEYBOARD_DELIVERY_REQUESTS,
};
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct CaptureApproval {
    request: u64,
    owner: KeyboardDeliveryOwner,
    window: u64,
    serial: u64,
    keyboard_epoch: u64,
    approval_epoch: u64,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeyboardCaptureState {
    approvals: Vec<CaptureApproval>,
    pressed: Option<u64>,
    toggle_down: bool,
    gesture_epoch: u64,
    gesture_keyboard_epoch: u64,
}

/// Current facts supplied by the runtime after modal/protection arbitration.
pub struct CaptureFacts<'a> {
    pub keyboard_epoch: u64,
    pub approval_epoch: u64,
    pub resource_epoch: u64,
    pub target: Option<u64>,
    pub interactive: bool,
    pub locked: bool,
    pub requests: &'a [KeyboardDeliveryRequest],
    pub owners: &'a [(u64, KeyboardDeliveryOwner)],
}
impl KeyboardCaptureState {
    pub fn pressed(&self) -> Option<u64> {
        self.pressed
    }
    pub fn set_pressed(&mut self, pressed: Option<u64>) {
        self.pressed = pressed;
    }
    pub fn toggle_down(&self) -> bool {
        self.toggle_down
    }
    pub fn set_toggle_down(&mut self, down: bool) {
        self.toggle_down = down;
    }
    fn approval(
        &self,
        request: &KeyboardDeliveryRequest,
        keyboard_epoch: u64,
        approval_epoch: u64,
    ) -> Option<&CaptureApproval> {
        self.approvals.iter().find(|approval| {
            approval.request == request.id
                && approval.owner.same_owner(request.owner)
                && approval.window == request.window
                && approval.keyboard_epoch == keyboard_epoch
                && approval.approval_epoch == approval_epoch
        })
    }
    pub fn approved(
        &self,
        request: &KeyboardDeliveryRequest,
        keyboard_epoch: u64,
        approval_epoch: u64,
    ) -> bool {
        self.approval(request, keyboard_epoch, approval_epoch)
            .is_some()
    }
    pub fn idle(&self) -> bool {
        self.approvals.is_empty() && self.pressed.is_none() && !self.toggle_down
    }
    pub fn settle(&mut self, facts: CaptureFacts<'_>) {
        if !facts.interactive
            || self.gesture_epoch != facts.resource_epoch
            || self.gesture_keyboard_epoch != facts.keyboard_epoch
        {
            self.pressed = None;
            self.toggle_down = false;
        }
        self.gesture_epoch = facts.resource_epoch;
        self.gesture_keyboard_epoch = facts.keyboard_epoch;
        if self.pressed.is_some() && self.pressed != facts.target {
            self.pressed = None;
        }
        self.approvals.retain(|approval| {
            approval.keyboard_epoch == facts.keyboard_epoch
                && approval.approval_epoch == facts.approval_epoch
                && facts.requests.iter().any(|request| {
                    request.id == approval.request
                        && request.window == approval.window
                        && request.owner.same_owner(approval.owner)
                })
                && facts.owners.iter().any(|(window, owner)| {
                    *window == approval.window && owner.same_owner(approval.owner)
                })
        });
        if facts.locked {
            *self = Self::default();
        }
    }
    /// The runtime establishes that this is a current local consent gesture.
    pub fn approve(
        &mut self,
        request: &KeyboardDeliveryRequest,
        serial: u64,
        keyboard_epoch: u64,
        approval_epoch: u64,
    ) {
        self.approvals.retain(|approval| {
            !approval.owner.same_owner(request.owner) || approval.window != request.window
        });
        if self.approvals.len() < MAX_KEYBOARD_DELIVERY_REQUESTS {
            self.approvals.push(CaptureApproval {
                request: request.id,
                owner: request.owner,
                window: request.window,
                serial,
                keyboard_epoch,
                approval_epoch,
            });
        }
    }
    pub fn release(&mut self, owner: KeyboardDeliveryOwner) {
        self.approvals
            .retain(|approval| !approval.owner.same_owner(owner));
        self.pressed = None;
    }
    pub fn lease(
        &self,
        request: &KeyboardDeliveryRequest,
        keyboard_epoch: u64,
        approval_epoch: u64,
        resource_epoch: u64,
        release: KeyboardReleaseChord,
    ) -> Option<KeyboardDeliveryLease> {
        self.approval(request, keyboard_epoch, approval_epoch)
            .map(|approved| KeyboardDeliveryLease {
                request: request.id,
                epoch: resource_epoch,
                keyboard_epoch,
                authorization_serial: approved.serial,
                authorization_epoch: approved.approval_epoch,
                release,
            })
    }
}
