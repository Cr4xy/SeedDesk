//! Network: every network this machine can reach, the switches that put it on
//! one, and the addresses, throughput and reason behind each connection.
//!
//! [`nm`] is NetworkManager as this page reads and writes it, [`client`] is
//! one conversation with it, [`host`] is the thread that follows it, [`model`]
//! is the machine those two describe, [`traffic`] is what the kernel says each
//! interface has really carried, [`enterprise`] and its companions set up an
//! organisation's 802.1X network, [`app`] holds the state and the behaviour,
//! [`sim`] and [`sim_client`] provide deliberate SIM PIN/PUK recovery,
//! [`layout`] decides where everything is, [`paint`] draws it, and
//! [`inspect`] describes it for **Point at...**. [`sheets`] are the
//! Connectivity, Airplane mode and Share sheets the page opens over itself.
//!
//! Settings retains its application-owned `watch` and `warn` modules: they
//! follow the network for the whole session and update the desktop's warning
//! list independently of this page.

pub mod app;
pub use seeddesk_app_network_manager::{
    captive, client, configuration, enterprise_client, enterprise_custody, host, nm,
    profile_client, profile_state, radio, radio_client, sharing, sharing_client, sim, sim_client,
    traffic, vpn_client,
};
pub mod configuration_app;
pub mod configuration_locale;
#[cfg(test)]
mod configuration_tests;
pub mod configuration_ui;
pub mod configuration_view;
pub mod enterprise;
#[cfg(test)]
mod enterprise_tests;
pub mod enterprise_ui;
#[cfg(any(test, feature = "test-support"))]
pub mod fixture;
pub mod format;
pub mod geom;
pub mod inspect;
pub mod layout;
pub mod model;
pub mod paint;
pub mod proxy_preferences;
pub mod sheets;
pub mod sim_ui;
pub mod theme;
mod ui;
pub(crate) use seeddesk_app_drawing::widget;

mod adapter;
pub use adapter::NetworkPage;
