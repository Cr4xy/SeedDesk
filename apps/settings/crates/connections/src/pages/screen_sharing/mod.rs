//! Remembered screen sharing. The desktop owns the choice, the remembered
//! programs and their keys; this page shows them and sends the person's
//! changes through [`model::Controller`].

mod locale;
pub(super) mod model;
pub(super) mod service;
pub(super) mod view;

#[cfg(test)]
mod tests;

/// The application's form actor owns the model; implementation details stay
/// inside this page family.
pub fn new_model() -> Box<dyn seeddesk_control_ui::Model> {
    Box::new(view::ScreenSharing::new())
}
