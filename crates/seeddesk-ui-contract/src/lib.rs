//! Plain data contracts exchanged between the core and toolkit crates (`seeddesk-ui`,
//! `seeddesk-text`, `seeddesk-interaction`, `seeddesk-accessibility`, `seeddesk-appearance`), which
//! reexport them at existing paths.
//! Keeping them here lets core-based programs avoid shaping, painting, sound, and bundled fonts.

pub mod app_calls;
pub mod application_phase;
pub mod background;
pub mod clock;
pub mod composition;
pub mod fonts;
pub mod hidden_characters;
pub mod inventory_identity;
pub mod inventory_text;
pub mod pointer;

pub use application_phase::ApplicationPhase;
