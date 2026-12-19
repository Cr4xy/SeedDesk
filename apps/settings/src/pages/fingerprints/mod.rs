//! Current-account management through the installed default fprintd reader.
//! The provider owns all biometric storage. This module changes no PAM policy.
pub mod controller;
pub mod model;
mod provider;

#[cfg(test)]
mod tests;
