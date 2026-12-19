//! Keyrings page talking to Secret Service over `seeddesk_app_services::private_bus` (`keyring`
//! opens a session on a non-UI thread via the bridge to the unlocked login keyring).
//! Never prompts for or sends a keyring password; locked keyrings are shown as locked.

pub mod app;
pub mod dialog;
#[cfg(test)]
mod fake_service;
#[cfg(test)]
mod fixture;
pub mod inspect;
pub mod keyring;
pub mod layout;
pub mod model;
pub mod paint;
pub mod theme;
pub(crate) use seeddesk_app_drawing::widget;
pub(crate) use seeddesk_app_services::keyring as secrets;

pub use app::KeyringsPage;
