//! Asset and env names shared by core (when installing assets and starting processes), broker
//! (passing them to apps and desktop generations), and the shared text library (reading font
//! faces).

/// Set by the broker for applications and desktop generations. The installed
/// asset directory belongs to the same account runtime as those executables.
pub const FONT_DIRECTORY_ENV: &str = "SEEDDESK_FONT_DIRECTORY";
pub const CJK_ASSET: &str = "seeddesk-font-cjk";
/// The shared app toolkit's added-language catalogs, installed once in the same
/// runtime data directory (`seeddesk_locale::messages::shared`).
pub const LOCALE_CATALOGS_ASSET: &str = "seeddesk-locale-catalogs";
