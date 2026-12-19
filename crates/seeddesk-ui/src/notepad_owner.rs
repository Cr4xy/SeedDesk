//! Wire format and fd handoff for routing a new item to an already-open Notepad `--owner` window
//! before asking the desktop to launch, avoiding a spurious launch frame.
//! Notepad owns the listener, concurrent-launch election, and item semantics.

use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Transfer a captured comparison's file ownership through its one-use socket.
/// The recipient can page it after the sender exits; no content crosses JSON.
pub use seeddesk_wait::{receive_descriptor, send_descriptor};

/// The directory below the session runtime directory that SeedDesk mounts
/// into Notepad's private runtime and into those of its callers. Everything
/// beside it belongs to one launch alone.
pub const RENDEZVOUS: &str = "app/seeddesk-notepad";

pub const SOCKET: &str = "owner.sock";

/// Hash format is a wire contract with already-running owner windows; do not change.
#[must_use]
pub fn directory(rendezvous: &Path, owner: &str) -> PathBuf {
    rendezvous.join(format!("owner-{:016x}", fnv1a(owner.as_bytes())))
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// What a sender hands an owner window: a file to open or an item to show,
/// and the activation token that lets the window come to the front.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request<Item> {
    pub owner: String,
    pub path: Option<Vec<u8>>,
    pub comparison: Option<Item>,
    pub activation: Option<String>,
}

impl<Item> Default for Request<Item> {
    fn default() -> Self {
        Self {
            owner: String::new(),
            path: None,
            comparison: None,
            activation: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Delivered,
    /// The window went away before it answered, and nothing it would have
    /// shown is left anywhere: a new window has to be started for it.
    WindowGone,
}

/// Connect to the open owner window in `directory`, returning `Ok(None)` when no window is
/// listening and `Err` if the socket exists but fails for another reason.
pub fn connect(directory: &Path) -> io::Result<Option<UnixStream>> {
    match UnixStream::connect(directory.join(SOCKET)) {
        Ok(stream) => Ok(Some(stream)),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Send `request` over `stream` in a single write (never byte by byte), waiting up to `patience`
/// for writing and again up to `patience` for the reply; errors on refusal or timeout.
pub fn send<Item: Serialize>(
    mut stream: UnixStream,
    request: &Request<Item>,
    patience: Duration,
) -> io::Result<Delivery> {
    stream.set_write_timeout(Some(patience))?;
    stream.set_read_timeout(Some(patience))?;
    let bytes = serde_json::to_vec(request)?;
    let sent = stream
        .write_all(&bytes)
        .and_then(|()| stream.shutdown(Shutdown::Write));
    if let Err(error) = sent {
        return gone_or(error);
    }
    let mut answer = [0];
    match stream.read(&mut answer) {
        Ok(0) => Ok(Delivery::WindowGone),
        Ok(_) if answer == [1] => Ok(Delivery::Delivered),
        Ok(_) => Err(io::Error::other(
            "Notepad could not deliver this item to its owner window.",
        )),
        Err(error) => gone_or(error),
    }
}

fn gone_or(error: io::Error) -> io::Result<Delivery> {
    if matches!(
        error.kind(),
        io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
    ) {
        Ok(Delivery::WindowGone)
    } else {
        Err(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    const PATIENCE: Duration = Duration::from_secs(30);

    /// A directory of this test's own, short enough for a socket path.
    struct Scratch(PathBuf);
    impl Scratch {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("np-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn request() -> Request<serde_json::Value> {
        Request {
            owner: "Mutator".to_owned(),
            comparison: Some(serde_json::json!({"name": "a.rs", "text": "x\n"})),
            activation: Some("token".to_owned()),
            ..Request::default()
        }
    }

    #[test]
    fn an_owner_keeps_the_directory_windows_already_open_listen_in() {
        assert_eq!(
            directory(Path::new("/run/r/app/seeddesk-notepad"), "Mutator"),
            Path::new("/run/r/app/seeddesk-notepad/owner-99d5cbab4b6d5fc9")
        );
        assert_ne!(
            directory(Path::new("/r"), "Mutator"),
            directory(Path::new("/r"), "Other")
        );
    }

    #[test]
    fn the_wire_format_is_the_one_open_windows_read() {
        assert_eq!(
            serde_json::to_string(&request()).unwrap(),
            r#"{"owner":"Mutator","path":null,"comparison":{"name":"a.rs","text":"x\n"},"activation":"token"}"#
        );
        assert!(
            serde_json::from_str::<Request<serde_json::Value>>(r#"{"owner":"M","extra":1}"#)
                .is_err()
        );
        let sparse: Request<serde_json::Value> = serde_json::from_str(r#"{"owner":"M"}"#).unwrap();
        assert_eq!(sparse.path, None);
    }

    #[test]
    fn no_listening_window_is_nothing_to_deliver_to() {
        let scratch = Scratch::new("none");
        assert!(connect(scratch.path()).unwrap().is_none());
        // A window that ended leaves its socket behind until the next owner
        // replaces it.
        drop(UnixListener::bind(scratch.path().join(SOCKET)).unwrap());
        assert!(connect(scratch.path()).unwrap().is_none());
    }

    #[test]
    fn a_listening_window_takes_the_request_refuses_it_or_goes_away() {
        let scratch = Scratch::new("live");
        let listener = UnixListener::bind(scratch.path().join(SOCKET)).unwrap();
        for (answer, expected) in [
            (Some(1), Ok(Delivery::Delivered)),
            (None, Ok(Delivery::WindowGone)),
            (Some(0), Err(())),
        ] {
            let stream = connect(scratch.path()).unwrap().unwrap();
            let window = std::thread::scope(|scope| {
                let window = scope.spawn(|| {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut bytes = Vec::new();
                    stream.read_to_end(&mut bytes).unwrap();
                    if let Some(answer) = answer {
                        stream.write_all(&[answer]).unwrap();
                    }
                    serde_json::from_slice::<Request<serde_json::Value>>(&bytes).unwrap()
                });
                let delivery = send(stream, &request(), PATIENCE).map_err(|_| ());
                assert_eq!(delivery, expected);
                window.join().unwrap()
            });
            assert_eq!(window, request());
        }
    }
}
