//! A theme's module as its `wasm-src/lib.rs` holds it. The tests also compile it
//! for this computer, as one of their own modules, and run its world there.

#![no_std]

pub mod world;

seeddesk_theme_sdk::trap_on_panic!();
