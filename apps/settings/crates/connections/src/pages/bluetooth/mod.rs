//! [`bluez`] handles BlueZ messages, snapshots, the pairing agent, and the system-bus thread;
//! [`model`] adapts observations for display.
//! [`app`] owns state and behavior, [`layout`] computes geometry, [`paint`] renders it, and
//! [`inspect`] serves **Point at...**.

pub mod app;
pub use seeddesk_app_bluetooth::bluez;
mod exchange;
#[cfg(any(test, feature = "test-support"))]
pub mod fixture;
pub mod geom;
pub mod inspect;
pub mod layout;
pub mod model;
pub mod paint;
pub mod pair_form;
mod pair_locale;
pub mod pair_panel;
pub mod theme;
pub(crate) use seeddesk_app_drawing::widget;

pub mod adapter;
pub use adapter::BluetoothPage;
