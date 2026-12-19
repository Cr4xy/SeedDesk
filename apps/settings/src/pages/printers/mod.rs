//! Printers: the print queues this machine has, the preferences this account
//! prints with, the jobs it has queued, and adding a printer through CUPS.

pub mod app;
pub mod drafts;
pub mod service;
pub mod test_page;
pub mod view;
pub(crate) use seeddesk_app_drawing::widget;

pub use app::PrintersPage;

#[cfg(test)]
use seeddesk_printing::test_support as printing_fixture;
