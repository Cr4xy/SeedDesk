//! Unused space of SeedDesk's own chrome the host hands a world module to
//! decorate: the panel bar's spare strip and ordinary windows' title-bar room.
//!
//! A slot is anonymous. It names its window by the world's made-up name and
//! carries no group, title or application; the renderer alone knows which
//! group of the desktop's scene the slot stands in. What a module puts in a
//! slot is drawn there at the chrome's own depth, clipped to where the slot
//! shows, so it may lie under the host's own text and controls' zones without
//! covering any of them: the slot's clips never do.

use seeddesk_scene::RectF;

/// Most slots one output hands a module.
pub const MAX_CHROME_SLOTS: usize = 64;
/// Most rectangles one slot shows in.
pub const MAX_CHROME_SLOT_CLIPS: usize = 8;
/// Most controls one slot links.
pub const MAX_CHROME_SLOT_CONTROLS: usize = 16;
/// Bytes `host_chrome_slot_info` writes: `slot_id: u64`, `kind: u32`,
/// `edge_flags: u32`, `bounds: [f32; 4]`, `anchor: [f32; 4]`,
/// `control_count: u32`, `active_control_index: i32` (-1 for none),
/// `anonymized_target_id: u64`, all little-endian.
pub const CHROME_SLOT_INFO_BYTES: usize = 64;

/// What chrome a slot is; part of the module interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum ChromeSlotKind {
    PanelBarSpare = 0,
    WindowTitleSpare = 1,
}

/// One slot, in its output's own logical pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct ChromeSlot {
    pub slot_id: u64,
    pub kind: ChromeSlotKind,
    pub edge_flags: u32,
    pub bounds: RectF,
    pub anchor: [f32; 4],
    /// Where the slot shows; what is drawn in it is clipped to each.
    pub visible_clips: Vec<RectF>,
    pub linked_controls: Vec<u64>,
    pub active_control_index: Option<u32>,
    pub anonymized_target_id: u64,
}

fn valid(rect: RectF) -> bool {
    rect.is_valid() && !rect.is_empty()
}

impl ChromeSlot {
    /// The same slot within every limit, its clips cut to its strip or its
    /// rail, or none when nothing of it would show.
    #[must_use]
    pub fn sanitized(mut self) -> Option<Self> {
        if self.slot_id == 0
            || !self.bounds.is_valid()
            || !self.anchor.iter().all(|v| v.is_finite())
        {
            return None;
        }
        let rail = RectF::new(
            self.anchor[0],
            self.anchor[1],
            self.anchor[2].max(0.0),
            self.anchor[3].max(0.0),
        );
        let areas = [self.bounds, rail];
        self.visible_clips = self
            .visible_clips
            .iter()
            .filter(|clip| clip.is_valid())
            .flat_map(|clip| {
                areas
                    .iter()
                    .filter(|area| valid(**area))
                    .filter_map(|area| clip.intersect(*area))
                    .filter(|cut| valid(*cut))
                    .collect::<Vec<_>>()
            })
            .take(MAX_CHROME_SLOT_CLIPS)
            .collect();
        self.linked_controls.truncate(MAX_CHROME_SLOT_CONTROLS);
        if self
            .active_control_index
            .is_some_and(|index| index as usize >= self.linked_controls.len())
        {
            self.active_control_index = None;
        }
        (!self.visible_clips.is_empty()).then_some(self)
    }

    /// Whether something with world bounds `rect` shows anywhere in the slot.
    #[must_use]
    pub fn shows(&self, rect: RectF) -> bool {
        rect.is_valid()
            && self
                .visible_clips
                .iter()
                .any(|clip| rect.intersect(*clip).is_some_and(valid))
    }

    /// The record `host_chrome_slot_info` writes.
    #[must_use]
    pub fn to_wire_bytes(&self) -> [u8; CHROME_SLOT_INFO_BYTES] {
        let mut out = [0u8; CHROME_SLOT_INFO_BYTES];
        out[0..8].copy_from_slice(&self.slot_id.to_le_bytes());
        out[8..12].copy_from_slice(&(self.kind as u32).to_le_bytes());
        out[12..16].copy_from_slice(&self.edge_flags.to_le_bytes());
        let b = self.bounds;
        for (i, v) in [b.x, b.y, b.width, b.height]
            .into_iter()
            .chain(self.anchor)
            .enumerate()
        {
            out[16 + 4 * i..20 + 4 * i].copy_from_slice(&v.to_le_bytes());
        }
        out[48..52].copy_from_slice(&(self.linked_controls.len() as u32).to_le_bytes());
        let active = self
            .active_control_index
            .and_then(|index| i32::try_from(index).ok())
            .unwrap_or(-1);
        out[52..56].copy_from_slice(&active.to_le_bytes());
        out[56..64].copy_from_slice(&self.anonymized_target_id.to_le_bytes());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot() -> ChromeSlot {
        ChromeSlot {
            slot_id: 9,
            kind: ChromeSlotKind::PanelBarSpare,
            edge_flags: 1,
            bounds: RectF::new(400.0, 2.0, 300.0, 36.0),
            anchor: [120.0, 37.0, 280.0, 3.0],
            visible_clips: vec![
                RectF::new(300.0, 0.0, 500.0, 40.0),
                RectF::new(120.0, 37.0, 280.0, 3.0),
            ],
            linked_controls: vec![5, 6],
            active_control_index: Some(1),
            anonymized_target_id: 0,
        }
    }

    #[test]
    fn a_slot_shows_only_within_its_strip_and_rail_and_its_record_is_fixed() {
        let slot = slot().sanitized().unwrap();
        // The first clip was cut to the strip (its rail part lies outside it).
        assert_eq!(slot.visible_clips[0], RectF::new(400.0, 2.0, 300.0, 36.0));
        assert!(slot.shows(RectF::new(390.0, 10.0, 20.0, 10.0)));
        assert!(slot.shows(RectF::new(200.0, 38.0, 4.0, 1.0)));
        assert!(!slot.shows(RectF::new(10.0, 10.0, 50.0, 10.0)));
        let bytes = slot.to_wire_bytes();
        assert_eq!(u64::from_le_bytes(bytes[0..8].try_into().unwrap()), 9);
        assert_eq!(u32::from_le_bytes(bytes[8..12].try_into().unwrap()), 0);
        assert_eq!(u32::from_le_bytes(bytes[12..16].try_into().unwrap()), 1);
        assert_eq!(f32::from_le_bytes(bytes[16..20].try_into().unwrap()), 400.0);
        assert_eq!(f32::from_le_bytes(bytes[44..48].try_into().unwrap()), 3.0);
        assert_eq!(u32::from_le_bytes(bytes[48..52].try_into().unwrap()), 2);
        assert_eq!(i32::from_le_bytes(bytes[52..56].try_into().unwrap()), 1);

        let mut nowhere = self::slot();
        nowhere.visible_clips = vec![RectF::new(0.0, 0.0, 10.0, 10.0)];
        assert!(nowhere.sanitized().is_none());
        let mut lost = self::slot();
        lost.active_control_index = Some(7);
        assert_eq!(lost.sanitized().unwrap().active_control_index, None);
        let mut unnamed = self::slot();
        unnamed.slot_id = 0;
        assert!(unnamed.sanitized().is_none());
    }
}
