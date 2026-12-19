//! The compositor halves of SeedDesk's own Wayland extensions, generated from
//! their descriptions in `protocols/` at compile time, exactly as
//! wayland-protocols generates the official ones.
//!
//! The client halves are generated from the same files in
//! `crates/seeddesk-protocol-clients`, so a compositor and a client can never
//! disagree about an extension's wire form. The generated code reaches
//! `wayland-server` through Smithay's own re-export, so it never drifts from
//! the version Smithay was built against. What travels over each extension and
//! the rules both ends obey stay with the rest of the shared code.

macro_rules! wayland_protocol_server {
    ($(#[$meta:meta])* $mod_name:ident, $xml_path:literal) => {
        $(#[$meta])*
        pub mod $mod_name {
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

            use smithay::reexports::wayland_server;
            use smithay::reexports::wayland_server::protocol::*;

            pub mod __interfaces {
                use smithay::reexports::wayland_server::backend as wayland_backend;
                use smithay::reexports::wayland_server::protocol::__interfaces::*;
                wayland_scanner::generate_interfaces!($xml_path);
            }
            use self::__interfaces::*;

            wayland_scanner::generate_server_code!($xml_path);
        }
    };
}

wayland_protocol_server!(
    /// The compositor half of `seeddesk-application-performance-v1`. What travels
    /// over it, and its bounds, is in [`crate::application_performance_protocol`].
    application_performance,
    "protocols/seeddesk-application-performance-v1.xml"
);

wayland_protocol_server!(
    /// The compositor half of `seeddesk-host-card-v1`, the one way the Mutator
    /// and Settings say one of their surfaces shows something the person decides.
    host_card,
    "protocols/seeddesk-host-card-v1.xml"
);

wayland_protocol_server!(hosted_content, "protocols/seeddesk-hosted-content-v1.xml");

wayland_protocol_server!(
    /// Compositor half of `seeddesk-press-trigger-v1`, declaring a control whose press the rest of
    /// the desktop never sees (contract in the protocol XML).
    press_trigger,
    "protocols/seeddesk-press-trigger-v1.xml"
);

wayland_protocol_server!(
    /// The compositor half of `seeddesk-shell-v1`, the extension a client uses to
    /// hand the desktop shell a surface of its own. The rules both ends obey are in
    /// [`crate::shell_protocol`].
    shell,
    "protocols/seeddesk-shell-v1.xml"
);

wayland_protocol_server!(
    /// The compositor half of `seeddesk-widget-inspector-v1`. The payloads it
    /// carries are in [`crate::widget_inspection`].
    widget_inspector,
    "protocols/seeddesk-widget-inspector-v1.xml"
);

wayland_protocol_server!(
    /// The compositor half of `seeddesk-window-menu-v1`, the one way a client tells
    /// the desktop what it wants offered in the menu the bar opens for its window.
    /// Its bounds are in [`crate::window_menu_protocol`].
    window_menu,
    "protocols/seeddesk-window-menu-v1.xml"
);
