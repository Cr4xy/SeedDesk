//! Settings page contracts and shared presentation adapters.
#![forbid(unsafe_code)]
pub mod activation;
pub mod form;
pub mod inspect;
pub mod localization;
pub mod page;
pub mod service_locale;
pub mod tabbed;
pub mod theme;
pub mod wake;

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
