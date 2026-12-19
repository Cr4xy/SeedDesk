//! Bounded HTTP, OAuth, and web-picture clients decoupled from the window toolkit, preserving
//! existing limits, failure outcomes, worker ownership, and cache formats. Feature `http-client`
//! builds headless; `http` adds rich-text web pictures and `sign-in` adds OAuth.
#[cfg(feature = "http-client")]
pub mod http;
#[cfg(feature = "sign-in")]
pub mod sign_in;
#[cfg(feature = "http")]
pub mod web_picture;

// One canonical toolkit type for both direct and legacy-facade consumers.
#[cfg(feature = "sign-in")]
use seeddesk_app_documents::markup;
#[cfg(feature = "http")]
use seeddesk_app_documents::rich_text;
#[cfg(feature = "http")]
use seeddesk_app_media::picture;
#[cfg(all(feature = "http", test))]
use seeddesk_app_media::png;
#[cfg(feature = "http-client")]
use seeddesk_app_services::proxy;
#[cfg(feature = "sign-in")]
use seeddesk_app_services::{keyring, open_file};
#[cfg(feature = "http")]
use seeddesk_app_storage::homes;
#[cfg(all(feature = "http-client", test))]
use seeddesk_app_storage::test_support;
#[cfg(all(feature = "http", test))]
use seeddesk_app_storage::test_support::{
    remove_scratch as remove_test_scratch, scratch_directory as test_scratch_directory,
};
pub use seeddesk_wait as wait;
