//! Account settings module: `model`, `service`, and `password` own all account/password logic;
//! `app` and `view` are pure UI leaves.
pub mod app;
pub mod model;
pub mod password;
pub mod service;
#[cfg(test)]
mod tests;
pub mod view;

pub use app::AccountPage;
