//! Command-line fields shared by the desktop and its session-bus holder.

/// The private filesystem directory the daemon alone listens in.
pub const SOCKET_DIRECTORY_ARGUMENT_PREFIX: &str = "--socket-directory=";

/// Own the declared session-integration names before starting a toolkit client.
pub const SESSION_SERVICES_ARGUMENT: &str = "--session-services";

/// Deny desktop keyring / Secret Service D-Bus names in the sealed bus policy.
pub const DENY_KEYRING_ARGUMENT: &str = "--deny-keyring";

/// Immutable generation declaration read before the native client starts.
pub const COOPERATION_REGISTRY_ARGUMENT_PREFIX: &str = "--cooperation-registry=";
/// Separate-instance intent suppresses both native relay and explicit reuse.
pub const COOPERATION_DISABLED_ARGUMENT: &str = "--cooperation=disabled";

pub const SUCCESSFUL_PROGRAM_EXIT_ARGUMENT_PREFIX: &str = "--successful-program-exit=";
/// Non-SeedDesk app started from its desktop entry: its exit status (e.g. single-instance handoff)
/// ends the holder normally. Being killed by a signal still ends the holder as a failure.
pub const INSTALLED_PROGRAM_ARGUMENT: &str = "--installed-program";
/// Internal holder mode that delivers the standard `org.freedesktop.Application`
/// call on the private bus it has just created.
pub const DBUS_ACTIVATE_ARGUMENT: &str = "--seeddesk-dbus-activate";
/// Internal mode for a bounded, typed application call on the new launch's
/// private bus. Never searches older buses for an unauthenticated name owner.
pub const DBUS_ACTIVATE_PAYLOAD_ARGUMENT: &str = "--seeddesk-dbus-activate-payload";
/// Internal holder mode that resolves one system MIME/scheme association and
/// preserves its activation proof through a standard D-Bus `Open` call.
pub const OPEN_RESOURCE_ARGUMENT: &str = "--seeddesk-open-resource";
/// The prefix on the one extra activation argument that names a URI for the
/// standard `Open` call rather than a desktop action for `ActivateAction`.
pub const DESKTOP_ENTRY_DBUS_OPEN_PREFIX: &str = "--open-uri=";
/// Association identity (`seeddesk-<app id>.desktop`) for repository apps that lack an on-disk
/// desktop entry and launch via the broker registry. SeedDesk's resource opener handles it before
/// the system opener; outside SeedDesk it names no real program.
pub const SEEDDESK_ASSOCIATION_PREFIX: &str = "seeddesk-";
pub const SEEDDESK_ASSOCIATION_SUFFIX: &str = ".desktop";

/// The bus configuration a sandboxed launch's daemon runs on in place of
/// `--config-file=`: it includes no machine configuration and starts only the
/// desktop's own services.
pub const SANDBOX_CONFIGURATION_ARGUMENT_PREFIX: &str = "--sandbox-config-file=";
/// The broker's sandbox rewrite names the launch's private folder
/// (`seeddesk_core::app_sandbox_launch`): the holder runs the bus there and
/// gives the program only a sandboxed, filtering bus proxy.
pub const APP_SANDBOX_ARGUMENT_PREFIX: &str = "--app-sandbox=";
/// The sandboxed app may reach the internet: the holder connects the
/// sandbox's own network namespace before the program runs.
pub const SANDBOX_INTERNET_ARGUMENT: &str = "--sandbox-internet";
/// The bus must be registered with the broker before the program starts,
/// whether or not the launch cooperates.
pub const REQUIRE_BUS_REGISTRATION_ARGUMENT: &str = "--require-bus-registration";
