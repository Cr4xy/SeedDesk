//! Neutral application activation values; transport and catalog policy stay in Settings.
/// Bar sound and microphone buttons both open the sound page via `outputs` and `inputs`.
pub const SECTION_OUTPUTS: &str = "outputs";
pub const SECTION_INPUTS: &str = "inputs";
/// The keyboard page's list of the shortcuts programs offer, opened at the
/// program the ask's device names.
pub const SECTION_SHORTCUTS: &str = "shortcuts";
/// The keyboard page's list of the desktop's own actions and their shortcuts.
pub const SECTION_DESKTOP_SHORTCUTS: &str = "desktop-shortcuts";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Show {
    pub section: String,
    /// Target within `section` using the backend's ID (sound-server device name, or application ID
    /// for shortcuts). Unknown IDs leave the current view unchanged.
    pub device: Option<String>,
}
