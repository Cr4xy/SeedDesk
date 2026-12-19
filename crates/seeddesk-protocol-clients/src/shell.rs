//! The client half of `seeddesk-shell-v1`, the extension a client uses to hand
//! the desktop shell a surface of its own, generated from
//! `protocols/seeddesk-shell-v1.xml`. The rules both ends obey are in
//! `seeddesk_core::shell_protocol`.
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
    wayland_scanner::generate_interfaces!("../../protocols/seeddesk-shell-v1.xml");
}
use self::__interfaces::*;

wayland_scanner::generate_client_code!("../../protocols/seeddesk-shell-v1.xml");
