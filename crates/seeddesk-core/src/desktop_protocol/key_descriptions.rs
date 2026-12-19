//! Bounded descriptions of the keymap actually accepted by the broker.

use super::*;
use anyhow::ensure;

pub const MAX_KEY_DESCRIPTIONS: usize = 256;

/// Accepted XKB key legend (not a text-insertion request); dead and nonprinting keys leave `text`
/// empty and keep `keysym`/name for localized generation labels, while painters never reconstruct
/// keymaps or compose from this.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyLegend {
    pub keysym: u32,
    pub symbol_name: String,
    pub text: String,
}

impl KeyLegend {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.symbol_name.len() <= 64 && !self.symbol_name.chars().any(char::is_control),
            "key symbol name is invalid"
        );
        ensure!(
            self.text.len() <= 64 && !self.text.chars().any(char::is_control),
            "key legend text is invalid"
        );
        Ok(())
    }
}

/// Four selector levels under active group and Caps/Num Lock; `None` means unsupported level-three
/// selector (never falls back to US).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyDescription {
    pub code: u32,
    pub base: KeyLegend,
    pub shift: KeyLegend,
    pub level_three: Option<KeyLegend>,
    pub shift_level_three: Option<KeyLegend>,
}

pub fn validate_key_description_codes(codes: &[u32]) -> Result<()> {
    ensure!(
        codes.len() <= MAX_KEY_DESCRIPTIONS,
        "too many key descriptions"
    );
    let mut seen = BTreeSet::new();
    for code in codes {
        ensure!(
            (1..=MAX_EVDEV_KEY_CODE).contains(code) && seen.insert(*code),
            "invalid or duplicate key description code"
        );
    }
    Ok(())
}

/// Subscription retains its codes for the generation lifetime (cleared by an empty query) and
/// re-emits with `request: None` only when map, group, relevant selector, or lock state changes; no
/// legends travel in state deltas.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyDescriptionsEvent {
    pub request: Option<u64>,
    pub keyboard_epoch: u64,
    pub group: u32,
    pub control: bool,
    pub alt: bool,
    pub logo: bool,
    pub shift: bool,
    pub level_three: bool,
    pub caps_lock: bool,
    pub num_lock: bool,
    pub keys: Vec<KeyDescription>,
}

impl KeyDescriptionsEvent {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.request != Some(0) && self.keyboard_epoch != 0,
            "key descriptions have no current lifetime"
        );
        let codes = self.keys.iter().map(|key| key.code).collect::<Vec<_>>();
        validate_key_description_codes(&codes)?;
        for key in &self.keys {
            key.base.validate()?;
            key.shift.validate()?;
            if let Some(legend) = &key.level_three {
                legend.validate()?;
            }
            if let Some(legend) = &key.shift_level_three {
                legend.validate()?;
            }
        }
        Ok(())
    }
}
