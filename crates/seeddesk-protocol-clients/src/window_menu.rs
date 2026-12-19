//! The client half of `seeddesk-window-menu-v1`, the one way a client tells
//! the desktop what it wants offered in the menu the bar opens for its window,
//! generated from `protocols/seeddesk-window-menu-v1.xml`, where its contract
//! is written down. Its bounds are in `seeddesk_core::window_menu_protocol`.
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
    wayland_scanner::generate_interfaces!("../../protocols/seeddesk-window-menu-v1.xml");
}
use self::__interfaces::*;

wayland_scanner::generate_client_code!("../../protocols/seeddesk-window-menu-v1.xml");
