use std::ffi::{OsStr, OsString};

fn main() {
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("SeedDesk runs as the login account. Sudo is only for the fixed host setup.");
        std::process::exit(1);
    }
    let mut arguments = std::env::args_os();
    let program = arguments.next().unwrap_or_default();
    let arguments = arguments.collect::<Vec<_>>();
    // Started through the `seeddesk-action` link on an application's PATH:
    // a command talking to the running desktop, never a broker of its own.
    if seeddesk::desktop_action_command::invoked_as(&program) {
        std::process::exit(seeddesk::desktop_action_command::run(&arguments));
    }
    if arguments
        .first()
        .is_some_and(|argument| argument == seeddesk_core::activation_exports::EXEC_ARGUMENT)
    {
        if let Err(error) = seeddesk_core::activation_exports::execute_request(&arguments) {
            eprintln!("SeedDesk could not start the requested session helper: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    // Must run while single-threaded so entering a user namespace succeeds.
    if arguments
        .first()
        .is_some_and(|arg| arg == seeddesk::compositor::APP_HOME_ASSEMBLY_ARGUMENT)
    {
        std::process::exit(seeddesk::compositor::run_app_home_assembly(&arguments[1..]));
    }
    if arguments
        .first()
        .is_some_and(|arg| arg == seeddesk::compositor::APP_OPEN_PATH_CHECK_ARGUMENT)
    {
        std::process::exit(seeddesk::compositor::run_app_open_path_check(
            &arguments[1..],
        ));
    }
    if arguments
        .first()
        .is_some_and(|arg| arg == seeddesk::compositor::APP_EGRESS_LAUNCHER_ARGUMENT)
    {
        std::process::exit(seeddesk::compositor::run_app_egress_launcher(
            &arguments[1..],
        ));
    }
    if monitor_brightness_helper_requested(&arguments) {
        std::process::exit(seeddesk::compositor::run_monitor_brightness_helper());
    }
    if arguments
        .first()
        .is_some_and(|arg| arg == seeddesk::authentication::HELPER_ARGUMENT)
    {
        std::process::exit(seeddesk::authentication::helper_main(&arguments));
    }
    if build_id_probe_requested(&arguments) {
        println!("{}", seeddesk::build_id());
        return;
    }
    if let Some((display, name)) = x_window_manager_naming_requested(&arguments) {
        // Spawned by the broker as the desktop user so it can access that login's X server, write
        // one property, and exit.
        // Cannot reach the desktop; on failure it only prints to the broker's stderr.
        if let Err(error) = seeddesk::compositor::name_x_window_manager(display, &name) {
            eprintln!("SeedDesk could not name the X window manager on :{display}: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    if let Some((display, scale)) = x_drag_bridge_requested(&arguments) {
        // Spawned by the broker as the desktop user over a handed-off Wayland connection to bridge
        // drags onto one X server and nothing else.
        // The desktop is unaffected by whatever it fails at.
        if let Err(error) = seeddesk::x_drag_bridge::run_x_drag_bridge(display, scale) {
            eprintln!("SeedDesk could not bridge drags onto :{display}: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    if let Err(error) = seeddesk::compositor::run() {
        tracing::error!(event = "fatal", error = %format_args!("{error:#}"));
        eprintln!("SeedDesk failed: {error:#}");
        std::process::exit(exit_status_for(&error));
    }
}

/// The broker's exit status for the error its run ended with: its own status
/// for a start that found no room for its program copies, so the session
/// supervisor can name the full disk, and 1 for every other failure.
fn exit_status_for(error: &anyhow::Error) -> i32 {
    if seeddesk::compositor::start_failed_for_room(error) {
        seeddesk::BROKER_EXIT_NO_ROOM
    } else {
        1
    }
}

fn build_id_probe_requested(arguments: &[OsString]) -> bool {
    matches!(arguments, [argument] if argument.as_os_str() == OsStr::new("--seeddesk-build-id"))
}

fn monitor_brightness_helper_requested(arguments: &[OsString]) -> bool {
    matches!(arguments, [argument] if argument.as_os_str() == OsStr::new("--seeddesk-monitor-brightness-v1"))
}

/// Matches the exact WM-naming CLI shape for the same reason as the build identity probe.
/// Any non-exact or partial argument list starts the broker, so a mistyped request is never treated
/// as a smaller version of it.
fn x_window_manager_naming_requested(arguments: &[OsString]) -> Option<(u32, String)> {
    let [argument, display, name] = arguments else {
        return None;
    };
    if argument.as_os_str() != OsStr::new(seeddesk::compositor::X_WINDOW_MANAGER_NAME_ARGUMENT) {
        return None;
    }
    Some((display.to_str()?.parse().ok()?, name.to_str()?.to_owned()))
}

/// The display and scale this binary was asked to bridge drags onto, and
/// `None` for every other argument list. Matched as an exact shape for the
/// same reason the naming request is.
fn x_drag_bridge_requested(arguments: &[OsString]) -> Option<(u32, u32)> {
    let [argument, display, scale] = arguments else {
        return None;
    };
    if argument.as_os_str() != OsStr::new(seeddesk::x_drag_bridge::X_DRAG_BRIDGE_ARGUMENT) {
        return None;
    }
    Some((
        display.to_str()?.parse().ok()?,
        scale.to_str()?.parse().ok()?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_without_room_exits_with_its_own_status_and_every_other_failure_with_one() {
        let no_room = anyhow::Error::new(seeddesk::compositor::NoRoomToStart { needed_mib: 3 })
            .context("start the broker");
        assert_eq!(exit_status_for(&no_room), seeddesk::BROKER_EXIT_NO_ROOM);
        assert_eq!(exit_status_for(&anyhow::anyhow!("another failure")), 1);
    }

    #[test]
    fn monitor_transactions_have_one_fixed_account_helper_request() {
        let marker = OsString::from("--seeddesk-monitor-brightness-v1");
        assert!(monitor_brightness_helper_requested(std::slice::from_ref(
            &marker
        )));
        assert!(!monitor_brightness_helper_requested(&[]));
        assert!(!monitor_brightness_helper_requested(&[
            marker,
            OsString::from("/dev/i2c-1")
        ]));
        assert!(!monitor_brightness_helper_requested(&[OsString::from(
            "--seeddesk-monitor-brightness-v2"
        )]));
    }

    #[test]
    fn only_the_exact_build_identity_probe_bypasses_broker_startup() {
        assert!(build_id_probe_requested(&[OsString::from(
            "--seeddesk-build-id"
        )]));
        assert!(!build_id_probe_requested(&[]));
        assert!(!build_id_probe_requested(&[OsString::from("--version")]));
        assert!(!build_id_probe_requested(&[
            OsString::from("--seeddesk-build-id"),
            OsString::from("unexpected"),
        ]));
    }

    #[test]
    fn only_the_exact_drag_bridge_request_bypasses_broker_startup() {
        let request = |parts: &[&str]| {
            x_drag_bridge_requested(&parts.iter().map(OsString::from).collect::<Vec<_>>())
        };
        let argument = seeddesk::x_drag_bridge::X_DRAG_BRIDGE_ARGUMENT;
        assert_eq!(request(&[argument, "7", "2"]), Some((7, 2)));
        assert_eq!(request(&[argument, "7"]), None, "a display and no scale");
        assert_eq!(request(&[argument]), None);
        assert_eq!(request(&[]), None);
        assert_eq!(
            request(&[argument, "seven", "2"]),
            None,
            "a display number that is not one"
        );
        assert_eq!(
            request(&[argument, "7", "half"]),
            None,
            "a scale that is not a whole number of pixels"
        );
        assert_eq!(
            request(&[argument, "7", "2", "extra"]),
            None,
            "more than the request is not the request"
        );
        assert_eq!(
            request(&[
                seeddesk::compositor::X_WINDOW_MANAGER_NAME_ARGUMENT,
                "7",
                "2"
            ]),
            None,
            "the other helper's request is not this one"
        );
    }

    #[test]
    fn only_the_exact_naming_request_bypasses_broker_startup() {
        let request = |parts: &[&str]| {
            x_window_manager_naming_requested(&parts.iter().map(OsString::from).collect::<Vec<_>>())
        };
        let argument = seeddesk::compositor::X_WINDOW_MANAGER_NAME_ARGUMENT;
        assert_eq!(
            request(&[argument, "7", "Metacity"]),
            Some((7, "Metacity".to_owned()))
        );
        assert_eq!(request(&[argument, "7"]), None, "a display and no name");
        assert_eq!(request(&[argument]), None);
        assert_eq!(request(&[]), None);
        assert_eq!(
            request(&[argument, "seven", "Metacity"]),
            None,
            "a display number that is not one"
        );
        assert_eq!(
            request(&[argument, "-1", "Metacity"]),
            None,
            "no server is behind a negative display"
        );
        assert_eq!(
            request(&[argument, "7", "Metacity", "extra"]),
            None,
            "more than the request is not the request"
        );
        assert_eq!(request(&["--seeddesk-build-id", "7", "Metacity"]), None);
    }

    #[test]
    fn app_egress_launcher_cli_validates_socket_separator_and_program() {
        let args = |parts: &[&str]| parts.iter().map(OsString::from).collect::<Vec<_>>();
        for invalid in [
            &[][..],
            &["--socket", "/tmp/egress.sock"],
            &["--socket", "/tmp/egress.sock", "--"],
            &["--socket", "/tmp/egress.sock", "--", ""],
            &["--", "/usr/bin/true"],
            &["--socket", "", "--", "/usr/bin/true"],
            &[
                "--unknown",
                "value",
                "--socket",
                "/tmp/egress.sock",
                "--",
                "/usr/bin/true",
            ],
            &[
                "--socket",
                "/tmp/a.sock",
                "--socket",
                "/tmp/b.sock",
                "--",
                "/usr/bin/true",
            ],
        ] {
            assert_ne!(
                seeddesk::compositor::run_app_egress_launcher(&args(invalid)),
                0,
                "invalid args unexpectedly succeeded: {invalid:?}"
            );
        }
    }
}
