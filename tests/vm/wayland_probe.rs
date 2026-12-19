//! Black-box Wayland VM probe binary copied beside the broker (excluded from the desktop catalog);
//! connects directly to the session socket to test public protocols without broker-only test
//! commands.

mod activation_probe;
mod clipboard_probe;
mod cursor_probe;
mod dnd_probe;
mod fixture_probe;
mod move_probe;
mod output_layout_probe;
mod pointer_lock_probe;
mod presentation_probe;
mod widget_pick_probe;
mod window_family_probe;
mod xdnd_probe;

use anyhow::Result;

fn main() -> Result<()> {
    if std::env::args_os().skip(1).eq(["--seeddesk-build-id"]) {
        println!("{}", seeddesk::build_id());
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("--resolve-system-executable") {
        let candidates = std::env::args().skip(2).collect::<Vec<_>>();
        let paths = candidates.iter().map(String::as_str).collect::<Vec<_>>();
        let resolved = seeddesk::system_executables::resolve_system_executable_candidates(
            &paths,
            "guest fixture executable",
        )?;
        println!("{}", resolved.display());
        return Ok(());
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--output-layout")) {
        return output_layout_probe::run();
    }
    if matches!(
        std::env::args_os().nth(1).as_deref(),
        Some(argument)
            if argument == std::ffi::OsStr::new("--activation-source")
                || argument == std::ffi::OsStr::new("--activation-client")
                || argument == std::ffi::OsStr::new("--activation-dbus-service")
    ) {
        return activation_probe::run();
    }
    if matches!(
        std::env::args_os().nth(1).as_deref(),
        Some(argument)
            if argument == std::ffi::OsStr::new("--clipboard-write")
                || argument == std::ffi::OsStr::new("--clipboard-read")
    ) {
        return clipboard_probe::run();
    }
    if matches!(
        std::env::args_os().nth(1).as_deref(),
        Some(argument)
            if argument == std::ffi::OsStr::new("--fixture-upload")
                || argument == std::ffi::OsStr::new("--fixture-download")
    ) {
        return fixture_probe::run();
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--widget-pick")) {
        return widget_pick_probe::run();
    }
    if matches!(
        std::env::args_os().nth(1).as_deref(),
        Some(argument)
            if argument == std::ffi::OsStr::new("--cursor-shape")
                || argument == std::ffi::OsStr::new("--popup-probe")
    ) {
        return cursor_probe::run();
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--window-family-x11")) {
        return window_family_probe::run();
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--dnd-role")) {
        return dnd_probe::run();
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--pointer-lock")) {
        return pointer_lock_probe::run();
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--window-move")) {
        return move_probe::run();
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--x-drop-target")) {
        return xdnd_probe::run();
    }
    presentation_probe::run()
}
