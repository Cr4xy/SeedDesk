//! Notification choices. The desktop owns policy and persistence; this page
//! shows them and sends the person's choices through [`model::Controller`].

mod locale;
pub(super) mod model;
pub(super) mod page;
pub(super) mod service;
mod view;

#[cfg(test)]
mod tests;
