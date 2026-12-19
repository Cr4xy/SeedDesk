//! Cohesive connection pages. Native leases and service clients live below this crate.
#![forbid(unsafe_code)]
use seeddesk_app_obex as obex;
#[cfg(test)]
use seeddesk_settings_ui::{activation, form, tabbed};
use seeddesk_settings_ui::{localization, page, service_locale, theme};
pub mod pages;
/// A page receives retained worker ownership and an application-owned wake,
/// without depending on an application's concrete shell or event-loop data.
pub struct Environment {
    pub workers: seeddesk_app_storage::owned_work::RunWorkers,
    pub wake: std::sync::Arc<dyn Fn() + Send + Sync>,
}
