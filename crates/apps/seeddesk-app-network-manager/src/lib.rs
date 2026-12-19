//! NetworkManager service models, clients and retained enterprise-save custody.
#![forbid(unsafe_code)]
pub use seeddesk_locale::message_value as service_locale;
pub mod captive;
pub mod client;
pub mod configuration;
pub(crate) mod dbus_util;
pub mod enterprise;
pub mod enterprise_client;
pub mod enterprise_custody;
#[cfg(test)]
mod enterprise_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod fixture;
pub mod host;
pub mod model;
pub mod nm;
pub mod profile_client;
pub mod profile_state;
#[cfg(test)]
mod profile_tests;
pub mod radio;
pub mod radio_client;
#[cfg(test)]
mod radio_tests;
pub mod sharing;
pub mod sharing_client;
#[cfg(test)]
mod sharing_tests;
pub mod sim;
pub mod sim_client;
#[cfg(test)]
mod sim_tests;
#[cfg(test)]
pub(crate) mod test_harness;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod traffic;
pub mod vpn_client;
