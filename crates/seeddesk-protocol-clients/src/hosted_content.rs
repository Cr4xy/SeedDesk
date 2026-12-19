//! The client half of `seeddesk-hosted-content-v1`, how two launches say that
//! a window of one shows content of the other, generated from
//! `protocols/seeddesk-hosted-content-v1.xml`, where its contract is written
//! down.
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
    wayland_scanner::generate_interfaces!("../../protocols/seeddesk-hosted-content-v1.xml");
}
use self::__interfaces::*;

wayland_scanner::generate_client_code!("../../protocols/seeddesk-hosted-content-v1.xml");
