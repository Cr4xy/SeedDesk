//! Unused space of SeedDesk's own chrome a theme's module may decorate, and the bar's
//! controls switching, as the desktop composed them for the visible scene.
//!
//! The desktop names windows by their numbers here; the broker turns each into the world's
//! made-up name before anything reaches a render daemon, and keeps the group a slot is drawn
//! in to itself.

use super::*;
use anyhow::ensure;

/// Most chrome slots one [`GpuScene`] carries.
pub const MAX_DESKTOP_CHROME_SLOTS: usize = 64;
/// Most control impulses one [`GpuScene`] carries.
pub const MAX_DESKTOP_CONTROL_IMPULSES: usize = 16;
/// Most visible rectangles one [`DesktopChromeSlot`] carries.
pub const MAX_DESKTOP_CHROME_SLOT_CLIPS: usize = 8;
/// Most controls one [`DesktopChromeSlot`] links.
pub const MAX_DESKTOP_CHROME_SLOT_CONTROLS: usize = 16;

/// What unused chrome a [`DesktopChromeSlot`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopChromeSlotKind {
    /// The panel bar's spare strip past its window buttons.
    PanelBarSpare,
    /// The room an ordinary window's title bar leaves beside its name.
    WindowTitleSpare,
}

/// One piece of unused chrome, in the session's logical pixels.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopChromeSlot {
    pub kind: DesktopChromeSlotKind,
    /// The output it stands on, by its place among the desktop's outputs.
    pub output_index: u32,
    /// The window whose title bar it is, for a title-bar slot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_window: Option<u64>,
    /// The bar's edge for a panel-bar slot: 0 bottom, 1 top, 2 left, 3 right.
    #[serde(default)]
    pub edge: u8,
    /// The spare strip.
    pub bounds: Rect,
    /// A panel bar's rail along its inner margin from the active button, or a title bar's
    /// registration point (its window's top left corner, no size).
    pub anchor: Rect,
    /// Where decorations may show, none overlapping a control or another window.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub visible_clips: Vec<Rect>,
    /// The windows of the bar's ungrouped buttons a panel-bar slot links, in bar order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_controls: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_control_index: Option<u32>,
}

/// How a bar button's completed action changed its window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopControlTransition {
    /// The button put its window away.
    Hide,
    /// The button brought its window back.
    Show,
    /// The button switched to its window.
    Switch,
}

impl DesktopControlTransition {
    /// The value a world module is told (`ControlStateChanged`).
    #[must_use]
    pub const fn value(self) -> f32 {
        match self {
            Self::Hide => -1.0,
            Self::Show => 1.0,
            Self::Switch => 0.5,
        }
    }
}

/// A real bar button completing an action on its window, once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopControlImpulse {
    /// Rises with every impulse, across generations, so a repeated click is told again and an
    /// impulse adopted once is never told twice.
    pub seq: u64,
    pub output_index: u32,
    pub control_window_id: u64,
    pub transition: DesktopControlTransition,
}

pub fn validate_chrome_slots(slots: &[DesktopChromeSlot]) -> Result<()> {
    ensure!(
        slots.len() <= MAX_DESKTOP_CHROME_SLOTS,
        "too many chrome slots ({} > {MAX_DESKTOP_CHROME_SLOTS})",
        slots.len()
    );
    for slot in slots {
        let sized = |rect: &Rect| rect.width >= 0 && rect.height >= 0;
        ensure!(
            sized(&slot.bounds) && sized(&slot.anchor) && slot.visible_clips.iter().all(sized),
            "a chrome slot has a negative size"
        );
        ensure!(
            slot.visible_clips.len() <= MAX_DESKTOP_CHROME_SLOT_CLIPS
                && slot.linked_controls.len() <= MAX_DESKTOP_CHROME_SLOT_CONTROLS
                && slot.edge <= 3,
            "a chrome slot carries too many clips or controls, or an unknown edge"
        );
        ensure!(
            slot.active_control_index
                .is_none_or(|index| (index as usize) < slot.linked_controls.len()),
            "a chrome slot's active control is not among its controls"
        );
        ensure!(
            (slot.kind == DesktopChromeSlotKind::WindowTitleSpare) == slot.target_window.is_some(),
            "only a title-bar chrome slot names a window"
        );
    }
    Ok(())
}

pub fn validate_control_impulses(impulses: &[DesktopControlImpulse]) -> Result<()> {
    ensure!(
        impulses.len() <= MAX_DESKTOP_CONTROL_IMPULSES,
        "too many control impulses ({} > {MAX_DESKTOP_CONTROL_IMPULSES})",
        impulses.len()
    );
    ensure!(
        impulses.windows(2).all(|pair| pair[0].seq < pair[1].seq),
        "control impulses must rise in sequence"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, width: i32, height: i32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    fn bar_slot() -> DesktopChromeSlot {
        DesktopChromeSlot {
            kind: DesktopChromeSlotKind::PanelBarSpare,
            output_index: 0,
            target_window: None,
            edge: 0,
            bounds: rect(400, 1041, 300, 38),
            anchor: rect(120, 1077, 280, 3),
            visible_clips: vec![rect(400, 1041, 300, 38), rect(120, 1077, 280, 3)],
            linked_controls: vec![7, 9],
            active_control_index: Some(0),
        }
    }

    #[test]
    fn chrome_slots_and_impulses_travel_as_changes_and_keep_to_their_limits() {
        let impulse = |seq| DesktopControlImpulse {
            seq,
            output_index: 0,
            control_window_id: 7,
            transition: DesktopControlTransition::Switch,
        };
        let scene = GpuScene {
            chrome_slots: vec![bar_slot()],
            control_impulses: vec![impulse(1)],
            ..GpuScene::default()
        };
        scene.validate(&[], &[rect(0, 0, 1920, 1080)]).unwrap();
        let changes = GpuSceneChanges::between(&GpuScene::default(), &scene).unwrap();
        let decoded: GpuSceneChanges =
            serde_json::from_str(&serde_json::to_string(&changes).unwrap()).unwrap();
        let mut held = GpuScene::default();
        decoded.write_into(&mut held);
        assert_eq!(held, scene);
        // The same click once more is a new impulse, and travels again.
        let again = GpuScene {
            control_impulses: vec![impulse(2)],
            ..scene.clone()
        };
        let changes = GpuSceneChanges::between(&scene, &again).unwrap();
        assert!(changes.chrome_slots.is_none() && changes.control_impulses.is_some());

        let mut stray = bar_slot();
        stray.target_window = Some(3);
        let mut untargeted = bar_slot();
        untargeted.kind = DesktopChromeSlotKind::WindowTitleSpare;
        let mut lost = bar_slot();
        lost.active_control_index = Some(5);
        let mut crowded = bar_slot();
        crowded.visible_clips = vec![rect(0, 0, 1, 1); MAX_DESKTOP_CHROME_SLOT_CLIPS + 1];
        for slot in [stray, untargeted, lost, crowded] {
            assert!(validate_chrome_slots(&[slot]).is_err());
        }
        assert!(validate_chrome_slots(&vec![bar_slot(); MAX_DESKTOP_CHROME_SLOTS + 1]).is_err());
        assert!(validate_control_impulses(&[impulse(2), impulse(2)]).is_err());
        assert!(validate_control_impulses(
            &(1..=MAX_DESKTOP_CONTROL_IMPULSES as u64 + 1)
                .map(impulse)
                .collect::<Vec<_>>()
        )
        .is_err());
        assert_eq!(DesktopControlTransition::Hide.value(), -1.0);
        assert_eq!(DesktopControlTransition::Show.value(), 1.0);
        assert_eq!(DesktopControlTransition::Switch.value(), 0.5);
    }
}
