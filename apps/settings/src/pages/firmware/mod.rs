//! Firmware updates via fwupd: downloads catalogues or updates only on explicit user press, leaving
//! verification and polkit authorization to fwupd.
pub mod controller;
pub mod fwupd;
pub mod model;
pub mod provider;

#[cfg(test)]
mod tests;
