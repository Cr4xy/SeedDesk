//! The current account's security keys, kept in the file pam_u2f reads
//! (`file`) and registered through pam-u2f's own `pamu2fcfg` (`register`)
//! only while no other key is plugged in (`authenticators`).
//! This module changes no PAM policy: the lock screen asks pam_u2f itself.
pub mod authenticators;
pub mod file;
pub mod register;

#[cfg(test)]
mod tests;
