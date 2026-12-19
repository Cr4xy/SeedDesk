use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The most desktops a person may keep. The values stored in generation state
/// are zero-based; the bar and keyboard present them as 1 through 10.
pub const VIRTUAL_DESKTOP_COUNT: usize = 10;
/// The desktops a session has until the person adds or removes one, and the
/// number every generation before adjustable desktops knew.
pub const ORIGINAL_DESKTOP_COUNT: usize = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VirtualDesktopWindow {
    pub desktop: u8,
    /// User-initiated minimize only; inactive-desktop hiding also clears presentation.shown and
    /// must not set this.
    pub minimized: bool,
    /// Reference-window policy follows the existing family. Old generations
    /// supply neither flag and keep their ordinary stacking and membership.
    #[serde(default)]
    pub keep_above: bool,
    #[serde(default)]
    pub all_desktops: bool,
}

impl VirtualDesktopWindow {
    pub fn on_desktop(self, desktop: usize) -> bool {
        self.all_desktops || usize::from(self.desktop) == desktop
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VirtualDesktops {
    /// Missing state comes from a generation that predates desktops. Its
    /// existing windows are adopted together onto desktop 1 exactly once.
    pub initialized: bool,
    /// The desktop of the display the person is working on: the one every
    /// display shows while they switch together.
    pub active: u8,
    pub windows: BTreeMap<u64, VirtualDesktopWindow>,
    #[serde(with = "desktop_slots")]
    pub focuses: [Option<u64>; VIRTUAL_DESKTOP_COUNT],
    #[serde(with = "desktop_slots")]
    pub bar_orders: [Vec<u64>; VIRTUAL_DESKTOP_COUNT],
}

impl Default for VirtualDesktops {
    fn default() -> Self {
        Self {
            initialized: false,
            active: 0,
            windows: BTreeMap::new(),
            focuses: [None; VIRTUAL_DESKTOP_COUNT],
            bar_orders: std::array::from_fn(|_| Vec::new()),
        }
    }
}

/// Serializes at least ORIGINAL_DESKTOP_COUNT slots so older 4-desktop generations still
/// deserialize.
mod desktop_slots {
    use super::{ORIGINAL_DESKTOP_COUNT, VIRTUAL_DESKTOP_COUNT};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S, T>(
        slots: &[T; VIRTUAL_DESKTOP_COUNT],
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
        T: Serialize + Default + PartialEq,
    {
        let used = slots
            .iter()
            .rposition(|slot| *slot != T::default())
            .map_or(0, |last| last + 1)
            .max(ORIGINAL_DESKTOP_COUNT);
        slots[..used].serialize(serializer)
    }

    pub fn deserialize<'de, D, T>(deserializer: D) -> Result<[T; VIRTUAL_DESKTOP_COUNT], D::Error>
    where
        D: Deserializer<'de>,
        T: Deserialize<'de> + Default,
    {
        let held = Vec::<T>::deserialize(deserializer)?;
        if held.len() > VIRTUAL_DESKTOP_COUNT {
            return Err(serde::de::Error::invalid_length(
                held.len(),
                &"no more entries than there may be desktops",
            ));
        }
        let mut held = held.into_iter();
        Ok(std::array::from_fn(|_| held.next().unwrap_or_default()))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopSwitching {
    #[default]
    Separately,
    Together,
}

impl DesktopSwitching {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

pub const MAX_DISPLAY_DESKTOPS: usize = 64;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DisplayDesktops {
    /// The desktop each present display shows, by its stable name. Empty
    /// while every display shows the active desktop.
    pub shown: BTreeMap<String, u8>,
    /// The display each window stood on when the desktop last looked, by
    /// the display's stable name. A window that leaves for another display
    /// while it is in sight takes the desktop shown there.
    pub windows: BTreeMap<u64, String>,
    /// The display the person last switched or worked on, which a desktop
    /// key switches while no window holds the keyboard.
    pub current: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn desktop_state_written_with_four_desktops_still_reads() {
        let desktops: VirtualDesktops = serde_json::from_value(serde_json::json!({
            "initialized": true,
            "active": 2,
            "windows": {},
            "focuses": [null, null, null, null],
            "bar_orders": [[], [], [], []],
        }))
        .expect("a four-desktop session reads");
        assert_eq!(desktops.active, 2);
        assert_eq!(desktops.focuses, [None; VIRTUAL_DESKTOP_COUNT]);
        assert!(
            serde_json::from_value::<VirtualDesktops>(serde_json::json!({
                "initialized": true,
                "active": 0,
                "windows": {},
                "focuses": vec![serde_json::Value::Null; 11],
                "bar_orders": [],
            }))
            .is_err()
        );
    }
}
