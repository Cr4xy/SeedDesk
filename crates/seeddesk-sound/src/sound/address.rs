//! Resolves the sound server socket, preferring `PULSE_SERVER` (set by SeedDesk to
//! `/run/user/<uid>/pulse/native` so all session apps share one server) and falling back to
//! standard runtime paths when launched outside a session.

use std::ffi::OsStr;
use std::path::PathBuf;

const SOCKET_LEAF: &str = "pulse/native";

#[must_use]
pub fn socket_path() -> PathBuf {
    socket_path_in(
        std::env::var_os("PULSE_SERVER").as_deref(),
        std::env::var_os("PULSE_RUNTIME_PATH").as_deref(),
        std::env::var_os("XDG_RUNTIME_DIR").as_deref(),
        rustix::process::getuid().as_raw(),
    )
}

/// [`socket_path`] for one environment: the stated address, then the server's
/// own runtime directory, then the session's, then the login session's
/// runtime directory for `uid`.
#[must_use]
pub fn socket_path_in(
    server: Option<&OsStr>,
    pulse_runtime: Option<&OsStr>,
    runtime: Option<&OsStr>,
    uid: u32,
) -> PathBuf {
    if let Some(stated) = server.and_then(|value| unix_socket_in(&value.to_string_lossy())) {
        return stated;
    }
    if let Some(directory) = pulse_runtime {
        return PathBuf::from(directory).join("native");
    }
    if let Some(directory) = runtime {
        return PathBuf::from(directory).join(SOCKET_LEAF);
    }
    PathBuf::from(format!("/run/user/{uid}")).join(SOCKET_LEAF)
}

/// Extracts the first Unix socket from a space-separated `PULSE_SERVER` list (stripping optional
/// `{machine}` prefix and `unix:` scheme). Skips network addresses because the server authenticates
/// clients via kernel Unix-socket credentials.
#[must_use]
pub fn unix_socket_in(value: &str) -> Option<PathBuf> {
    value.split_whitespace().find_map(|address| {
        let address = address.rsplit_once('}').map_or(address, |(_, rest)| rest);
        let path = address.strip_prefix("unix:").unwrap_or(address);
        path.starts_with('/').then(|| PathBuf::from(path))
    })
}

#[cfg(test)]
mod tests {
    use super::{socket_path, socket_path_in, unix_socket_in};
    use std::ffi::OsStr;
    use std::path::PathBuf;

    #[test]
    fn the_address_seeddesk_hands_an_application_is_the_one_that_is_opened() {
        let unix = Some(PathBuf::from("/run/user/1000/pulse/native"));
        assert_eq!(unix_socket_in("unix:/run/user/1000/pulse/native"), unix);
        assert_eq!(unix_socket_in("/run/user/1000/pulse/native"), unix);
        // A machine id in front of it, which is how a full address is written.
        assert_eq!(
            unix_socket_in("{7f9a}unix:/run/user/1000/pulse/native"),
            unix
        );
        assert_eq!(
            unix_socket_in("tcp:studio.local:4713 unix:/run/user/1000/pulse/native"),
            unix,
            "a network address carries no credentials, so it is passed over"
        );
        assert_eq!(
            unix_socket_in("tcp:192.0.2.4:4713 {abc}unix:/run/user/1000/pulse/native"),
            unix
        );
        // A server no client can open a socket to is answered with nothing, so
        // the caller falls back to the session's own.
        assert_eq!(unix_socket_in("tcp:studio.local:4713"), None);
        assert_eq!(unix_socket_in(""), None);
        assert_eq!(unix_socket_in("   "), None);
    }

    #[test]
    fn without_a_stated_address_the_session_s_own_server_is_where_the_sound_goes() {
        assert_eq!(
            socket_path_in(
                Some(OsStr::new("unix:/stated/native")),
                Some(OsStr::new("/pulse")),
                Some(OsStr::new("/run/user/7")),
                7
            ),
            PathBuf::from("/stated/native"),
            "the stated address wins over every fallback"
        );
        assert_eq!(
            socket_path_in(
                Some(OsStr::new("tcp:studio.local:4713")),
                Some(OsStr::new("/pulse")),
                None,
                7
            ),
            PathBuf::from("/pulse/native")
        );
        assert_eq!(
            socket_path_in(None, None, Some(OsStr::new("/run/user/7")), 7),
            PathBuf::from("/run/user/7/pulse/native")
        );
        assert_eq!(
            socket_path_in(None, None, None, 1000),
            PathBuf::from("/run/user/1000/pulse/native"),
            "the login session's runtime directory, where SeedDesk addressed it"
        );
        // Whatever this machine's environment says now, the answer is a path
        // a socket can be opened at.
        assert!(socket_path().is_absolute());
    }
}
