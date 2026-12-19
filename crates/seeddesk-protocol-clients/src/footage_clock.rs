//! The client half of `seeddesk-footage-clock-v1`, generated from
//! `protocols/seeddesk-footage-clock-v1.xml`. Compiled only with the
//! `footage` feature, which no production build selects: the global exists
//! only in the headless recorder.
#![allow(
    dead_code,
    clippy::all,
    clippy::pedantic,
    missing_docs,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    unused_imports,
    unused_unsafe,
    unused_variables
)]

use wayland_client;
use wayland_client::protocol::*;

pub mod __interfaces {
    use wayland_client::backend as wayland_backend;
    use wayland_client::protocol::__interfaces::*;
    wayland_scanner::generate_interfaces!("../../protocols/seeddesk-footage-clock-v1.xml");
}
use self::__interfaces::*;

wayland_scanner::generate_client_code!("../../protocols/seeddesk-footage-clock-v1.xml");
