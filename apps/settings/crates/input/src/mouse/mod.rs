//! Mouse & Touchpad settings page. `service` is the sole boundary to the desktop session; `model`,
//! `app`, `layout`, `art`/`paint`, and `inspect` separate domain state, UI logic, geometry,
//! rendering, and inspection.

pub mod app;
pub mod art;
mod buttons;
#[cfg(any(test, feature = "test-support"))]
pub mod fixture;
pub mod geom;
pub mod inspect;
pub mod layout;
pub mod model;
pub mod paint;
#[cfg(any(test, feature = "test-support"))]
pub mod performance;
pub mod service;
pub mod theme;
pub(crate) use seeddesk_app_drawing::widget;

mod adapter;
pub use adapter::MousePage;

#[cfg(test)]
mod localization_tests;

#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    pub use super::buttons::Monitor;
    pub fn controlled_buttons() -> (Monitor, std::sync::Arc<std::sync::Mutex<Option<[bool; 3]>>>) {
        Monitor::controlled()
    }
}
