//! Paint's safe native QR boundary and finite helper protocol. The window
//! binary keeps `forbid(unsafe_code)`; only this owned library calls the C ABI.
#![deny(unsafe_op_in_unsafe_fn)]
#[cfg(test)]
#[path = "../native_inputs.rs"]
mod native_inputs;
mod qr_native;
pub mod qr_provider;
