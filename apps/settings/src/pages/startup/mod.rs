//! Startup Applications settings: all queries and changes go through SeedDesk's authenticated
//! desktop service, and changes apply to the next session.

pub mod app;
pub mod inspect;
pub mod layout;
pub mod paint;
pub mod service;
pub(crate) use seeddesk_app_drawing::widget;

mod adapter;
mod background;
mod intents;
mod order;
pub use adapter::StartupPage;
