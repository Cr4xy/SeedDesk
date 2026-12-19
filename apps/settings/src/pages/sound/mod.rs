//! Sound settings page built on `seeddesk_sound` (PulseAudio native protocol) across
//! `host`/`app`/`layout`/`paint`/`inspect`, opened via `crate::activation`.
//! `hardware` tracks per-device controls over a separate device-controls channel unknown to the
//! sound server.

pub mod app;
#[cfg(test)]
mod fixture;
pub mod footage;
pub mod format;
pub mod hardware;
pub mod host;
pub mod inspect;
pub mod layout;
#[cfg(test)]
mod live;
pub mod paint;
pub mod theme;

mod adapter;
pub use adapter::SoundPage;
