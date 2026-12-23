//! Unused space of SeedDesk's own chrome a module may decorate: the panel
//! bar's spare strip past its window buttons, and the room an ordinary
//! window's title bar leaves beside its name.
//!
//! The host hands an output's slots only while `world_render_output` draws
//! it, and only to a theme granted them (`link_controls` for the panel bar,
//! `react_to_windows` for title bars) whose bundle asks for them. What a
//! module draws in a slot's group is drawn at the chrome's own depth, under
//! every window and menu that stands over it, and clipped to where the slot
//! shows; no layer need be granted for it. A slot names its window and its
//! bar's controls only by the world's made-up names.

use crate::{ffi, Group, HostError, Rect, CHROME_SLOT_INFO_BYTES};

/// What chrome a slot is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum ChromeSlotKind {
    /// The panel bar's spare strip, and a rail along its inner margin from
    /// the engaged button to it ([`ChromeSlot::anchor`]).
    PanelBarSpare = 0,
    /// The room beside a window's name in its title bar;
    /// [`ChromeSlot::anchor`] is the window's top left corner.
    WindowTitleSpare = 1,
}

/// One slot of the output being drawn, in its logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChromeSlot {
    /// Where it stands among the output's slots this frame.
    pub index: u32,
    /// Names the slot while it stands; [`ChromeSlot::emit_group`] takes it.
    pub slot_id: u64,
    pub kind: ChromeSlotKind,
    /// Bits 0-1: the bar's edge (0 bottom, 1 top, 2 left, 3 right).
    pub edge_flags: u32,
    pub bounds: Rect,
    pub anchor: Rect,
    pub control_count: u32,
    pub active_control: Option<u32>,
    /// The window's world name for a title-bar slot, else 0.
    pub target_id: u64,
}

impl ChromeSlot {
    /// Reads the little-endian record `host_chrome_slot_info` writes.
    #[must_use]
    pub fn from_wire_bytes(index: u32, bytes: &[u8; CHROME_SLOT_INFO_BYTES]) -> Option<Self> {
        let u64_at = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let f32_at = |at: usize| f32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let rect =
            |at: usize| Rect::new(f32_at(at), f32_at(at + 4), f32_at(at + 8), f32_at(at + 12));
        let kind = match u32_at(8) {
            0 => ChromeSlotKind::PanelBarSpare,
            1 => ChromeSlotKind::WindowTitleSpare,
            _ => return None,
        };
        let active = i32::from_le_bytes(bytes[52..56].try_into().unwrap());
        Some(Self {
            index,
            slot_id: u64_at(0),
            kind,
            edge_flags: u32_at(12),
            bounds: rect(16),
            anchor: rect(32),
            control_count: u32_at(48),
            active_control: u32::try_from(active).ok(),
            target_id: u64_at(56),
        })
    }

    /// The world name of the slot's `control`th linked control, in bar order: the same number
    /// a [`crate::WorldEvent::ControlStateChanged`] for it carries. None past the end, or for a
    /// control whose window the world was not told of.
    #[must_use]
    pub fn control(&self, control: u32) -> Option<u64> {
        if control >= self.control_count {
            return None;
        }
        // SAFETY: takes no pointer.
        let answer = unsafe { ffi::host_chrome_slot_control(self.index as i32, control as i32) };
        u64::try_from(answer).ok().filter(|name| *name != 0)
    }

    /// Opens a group in this slot, faded by `opacity`; everything emitted into it is drawn in
    /// the slot.
    #[must_use]
    pub fn emit_group(&self, opacity: f32) -> Option<Group> {
        emit_chrome_slot_group(self.slot_id, opacity)
    }
}

/// How many slots the output being drawn has; 0 outside `world_render_output`.
#[must_use]
pub fn chrome_slot_count() -> u32 {
    // SAFETY: takes no pointer.
    u32::try_from(unsafe { ffi::host_chrome_slot_count() }).unwrap_or(0)
}

/// The output's `index`th slot.
pub fn chrome_slot(index: u32) -> Result<ChromeSlot, HostError> {
    let mut bytes = [0u8; CHROME_SLOT_INFO_BYTES];
    // SAFETY: the buffer holds the record's size.
    HostError::check(unsafe { ffi::host_chrome_slot_info(index as i32, bytes.as_mut_ptr()) })?;
    ChromeSlot::from_wire_bytes(index, &bytes).ok_or(HostError::InvalidInput)
}

/// Every slot of the output being drawn.
#[must_use]
pub fn chrome_slots() -> ChromeSlots {
    ChromeSlots {
        next: 0,
        count: chrome_slot_count(),
    }
}

/// The slots [`chrome_slots`] walks.
#[derive(Clone, Debug)]
pub struct ChromeSlots {
    next: u32,
    count: u32,
}

impl Iterator for ChromeSlots {
    type Item = ChromeSlot;

    fn next(&mut self) -> Option<ChromeSlot> {
        while self.next < self.count {
            let index = self.next;
            self.next += 1;
            if let Ok(slot) = chrome_slot(index) {
                return Some(slot);
            }
        }
        None
    }
}

/// Opens a group in the slot named `slot_id`, or none when the output has no such slot.
#[must_use]
pub fn emit_chrome_slot_group(slot_id: u64, opacity: f32) -> Option<Group> {
    let slot_id = i64::try_from(slot_id).ok()?;
    // SAFETY: takes no pointer.
    Group::in_chrome_slot(unsafe { ffi::host_emit_chrome_slot_group(slot_id, opacity) })
}
