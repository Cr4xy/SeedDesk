//! The Wayland extension a client uses to hand the desktop shell a surface of
//! its own, and the rules both ends of it obey.
//!
//! A window is laid out by the desktop and drawn beneath the shell. An inlay
//! is the other kind of client surface: one the shell sets into its own
//! furniture and draws above its art, at a place and a size the shell alone
//! decides. The compositor owns the surface, the role, and the clipping; which
//! inlays the desktop finds room for, and where, is generation policy.
//!
//! The protocol carries a role name the compositor never reads. That is what
//! keeps the broker free of the feature: a tray icon, an applet, and a readout
//! are the same primitive with different names, and only the generation
//! decides what any of the names mean.

/// The role a `wl_surface` takes when it becomes an inlay. A surface carries
/// exactly one role for its whole life, so this is also what refuses a client
/// that tries to make a window out of an inlay or an inlay out of a window.
pub const INLAY_SURFACE_ROLE: &str = "seeddesk_inlay";

/// The longest role name the protocol accepts. Long enough for any name worth
/// reading, short enough that a client cannot make the desktop's state carry a
/// document.
pub const MAX_INLAY_ROLE_BYTES: usize = 64;

/// Role name SeedDesk's shell reads for bar tray icons. Generation policy (not broker-enforced),
/// published here so clients can name it; other generations may ignore it.
pub const TRAY_ICON_ROLE: &str = "tray_icon";

/// Application ID SeedDesk's Mutator declares on its windows. Because SeedDesk installs no desktop
/// entry for the Mutator, this shared constant is the sole link between its windows and how the
/// shell names and draws them.
pub const MUTATOR_CLIENT_APP_ID: &str = "org.seeddesk.Mutator";

/// Validate inlay role name (1..=MAX_INLAY_ROLE_BYTES of ASCII alphanumeric, _, -, .). Restricting
/// the alphabet keeps roles as identifiers rather than letting clients smuggle titles, paths, or
/// documents into desktop state.
#[must_use]
pub fn valid_inlay_role(role: &str) -> bool {
    (1..=MAX_INLAY_ROLE_BYTES).contains(&role.len())
        && role
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

/// Built-in Settings application identity used by shell service and attention routes.
pub const SETTINGS_APPLICATION_ID: &str = "settings";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_role_is_an_identifier_of_bounded_length() {
        assert!(valid_inlay_role(TRAY_ICON_ROLE));
        assert!(valid_inlay_role("a"));
        assert!(valid_inlay_role("com.example.Applet-2"));
        assert!(valid_inlay_role(&"r".repeat(MAX_INLAY_ROLE_BYTES)));
        assert!(!valid_inlay_role(""));
        assert!(!valid_inlay_role(&"r".repeat(MAX_INLAY_ROLE_BYTES + 1)));
    }

    /// Everything a role could smuggle into the desktop's state is refused at
    /// the alphabet rather than anywhere downstream of it.
    #[test]
    fn a_role_carries_no_message() {
        for refused in [
            "tray icon",
            "tray\nicon",
            "/home/someone/secret",
            "Report für Montag",
            "tray\0icon",
        ] {
            assert!(
                !valid_inlay_role(refused),
                "{refused:?} is not an identifier"
            );
        }
    }
}
