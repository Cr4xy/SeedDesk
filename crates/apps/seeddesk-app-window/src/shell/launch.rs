//! Repository apps share one launch contract: build checks pass --seeddesk-build-id (the broker
//! reads the stamped slot instead), catalog entries gate open_path, command_argv, and
//! --seeddesk-background, and invalid launches fail in prose with exit status 2.

use std::error::Error;
use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

pub const BUILD_IDENTITY: &str = "--seeddesk-build-id";
pub const BACKGROUND: &str = "--seeddesk-background";
pub const COMMAND_ARGV_PREFIX: &[u8] = b"--seeddesk-command-argv=";
/// Mirrored from the broker protocol's launch-value bound, so a hand-started
/// app obeys the same contract.
const MAX_COMMAND_JSON_BYTES: usize = 4096;
const MAX_COMMAND_ARGUMENTS: usize = 64;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Startup {
    /// The one path an `open_path` app was given. It stays an operating
    /// system path, so a valid non-UTF-8 file name is never refused or
    /// changed for crossing the launch boundary.
    pub path: Option<PathBuf>,
    /// The structured command a `command_argv` app was given, decoded before
    /// anything is started and never joined into shell text.
    pub command: Option<Vec<OsString>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Launch {
    BuildIdentity,
    Background,
    Window(Startup),
}

/// Which arguments one app accepts, by the words its catalog entry declares.
#[derive(Clone, Copy)]
pub struct Arguments {
    name: &'static str,
    path: bool,
    command: bool,
    background: Option<fn() -> i32>,
}

impl Arguments {
    /// An app that accepts no argument but the identity probe. `name` is how
    /// its messages begin: its catalog identifier.
    #[must_use]
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            path: false,
            command: false,
            background: None,
        }
    }

    #[must_use]
    pub const fn path(mut self) -> Self {
        self.path = true;
        self
    }

    #[must_use]
    pub const fn command(mut self) -> Self {
        self.command = true;
        self
    }

    /// It declared a background half, which `half` runs; its answer is the
    /// process's exit status.
    #[must_use]
    pub const fn background(mut self, half: fn() -> i32) -> Self {
        self.background = Some(half);
        self
    }

    /// Reads arguments after argv[0], returning a user-facing error if they do not match the app's
    /// declared catalog options.
    pub fn read(&self, arguments: impl IntoIterator<Item = OsString>) -> Result<Launch, String> {
        let arguments = arguments.into_iter().collect::<Vec<_>>();
        match arguments.as_slice() {
            [only] if only == BUILD_IDENTITY => return Ok(Launch::BuildIdentity),
            [only] if only == BACKGROUND && self.background.is_some() => {
                return Ok(Launch::Background)
            }
            _ => {}
        }
        let mut startup = Startup::default();
        for argument in arguments {
            let bytes = argument.as_bytes();
            if let Some(encoded) = bytes.strip_prefix(COMMAND_ARGV_PREFIX) {
                if !self.command {
                    return Err(self.refusal());
                }
                if startup.command.is_some() {
                    return Err(format!("{} received more than one command", self.name));
                }
                startup.command = Some(self.command_from(encoded)?);
            } else if !self.path || bytes.starts_with(b"-") || startup.path.is_some() {
                return Err(self.refusal());
            } else {
                startup.path = Some(PathBuf::from(argument));
            }
        }
        Ok(Launch::Window(startup))
    }

    /// Read this process's own arguments and act on all but a window: print
    /// the identity, run the background half, or refuse in words with exit
    /// status 2. What is left is the window to open.
    #[must_use]
    pub fn start(self) -> Startup {
        self.start_with(std::env::args_os().skip(1))
    }

    /// Start from arguments an app has stripped its own local options from.
    /// Identity probes, refusal and background startup retain the shared rules.
    #[must_use]
    pub fn start_with(self, arguments: impl IntoIterator<Item = OsString>) -> Startup {
        match self.read(arguments) {
            Ok(Launch::Window(startup)) => startup,
            Ok(Launch::BuildIdentity) => {
                println!("{}", crate::widget::build_id());
                std::process::exit(0);
            }
            Ok(Launch::Background) => {
                let half = self.background.unwrap_or(|| 2);
                std::process::exit(half());
            }
            Err(refusal) => {
                eprintln!("{}: {refusal}", self.name);
                std::process::exit(2);
            }
        }
    }

    fn refusal(&self) -> String {
        match (self.path, self.command) {
            (false, false) => format!("{} accepts no arguments", self.name),
            (true, false) => format!("{} accepts either no path or one path to open", self.name),
            (false, true) => format!("{} accepts at most one command to run", self.name),
            (true, true) => format!(
                "{} accepts at most one path and one command to run",
                self.name
            ),
        }
    }

    fn command_from(&self, encoded: &[u8]) -> Result<Vec<OsString>, String> {
        if encoded.is_empty() || encoded.len() > MAX_COMMAND_JSON_BYTES {
            return Err(format!(
                "{} received an empty or oversized command",
                self.name
            ));
        }
        let invalid = || format!("{} received an invalid command argument vector", self.name);
        let arguments: Vec<String> = serde_json::from_slice(encoded).map_err(|_| invalid())?;
        if arguments.is_empty()
            || arguments.len() > MAX_COMMAND_ARGUMENTS
            || arguments[0].is_empty()
            || arguments.iter().any(|argument| argument.contains('\0'))
        {
            return Err(invalid());
        }
        Ok(arguments.into_iter().map(OsString::from).collect())
    }
}

/// A normal reason to leave without opening a window, shown on the desktop.
/// This is an outcome of the requested launch, rather than an application crash.
#[derive(Debug)]
pub struct Declined {
    title: String,
    message: String,
}

impl Declined {
    #[must_use]
    pub fn new(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for Declined {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.message)
    }
}

impl Error for Declined {}

pub use seeddesk_app_storage::diagnostic::diagnostic_line;

/// End the process with status 0 for a completed or declined launch, or
/// status 1 for an unexpected error. A declined launch posts its explanation
/// before exiting, so the notification cannot be lost in a worker queue.
pub fn finish(name: &str, outcome: Result<(), Box<dyn Error>>) -> ! {
    // run() has returned and dropped its application and windows. Finite
    // recovery drains must finish before exit can end their worker threads.
    seeddesk_app_storage::drains::finish_drains();
    std::process::exit(finish_status(
        name,
        outcome,
        crate::notifications::show_once,
    ));
}

fn finish_status(
    name: &str,
    outcome: Result<(), Box<dyn Error>>,
    mut notify: impl FnMut(&str, crate::notifications::Notification) -> Result<(), String>,
) -> i32 {
    match outcome {
        Ok(()) => 0,
        Err(error) => {
            if let Some(declined) = error.downcast_ref::<Declined>() {
                let note =
                    crate::notifications::Notification::new(&declined.title, &declined.message);
                if let Err(reason) = notify(&declined.title, note) {
                    diagnostic_line(format_args!(
                        "{name}: {error} (could not show the notification: {reason})"
                    ));
                }
                0
            } else {
                diagnostic_line(format_args!("{name}: {error}"));
                1
            }
        }
    }
}

#[cfg(test)]
#[path = "launch_tests.rs"]
mod outcome_tests;

#[cfg(test)]
mod tests {
    use std::ffi::{OsStr, OsString};
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::path::PathBuf;

    use super::{Arguments, Launch, Startup, COMMAND_ARGV_PREFIX, MAX_COMMAND_JSON_BYTES};

    fn read(arguments: Arguments, given: &[&str]) -> Result<Launch, String> {
        arguments.read(given.iter().map(OsString::from))
    }

    fn command(value: &[u8]) -> OsString {
        let mut argument = OsString::from(OsStr::from_bytes(COMMAND_ARGV_PREFIX));
        argument.push(OsStr::from_bytes(value));
        argument
    }

    #[test]
    fn the_probe_and_an_empty_launch_are_every_apps() {
        let plain = Arguments::new("fixture-app");
        assert_eq!(
            read(plain, &["--seeddesk-build-id"]),
            Ok(Launch::BuildIdentity)
        );
        assert_eq!(read(plain, &[]), Ok(Launch::Window(Startup::default())));
        let refusal = read(plain, &["/tmp/a"]).unwrap_err();
        assert_eq!(refusal, "fixture-app accepts no arguments");
        assert!(
            read(plain, &["--seeddesk-background"]).is_err(),
            "only an app with a background half is started as one"
        );
    }

    #[test]
    fn a_background_half_is_started_by_its_one_argument_alone() {
        let watching = Arguments::new("stopwatch").background(|| 0);
        assert_eq!(
            read(watching, &["--seeddesk-background"]),
            Ok(Launch::Background)
        );
        assert!(read(watching, &["--seeddesk-background", "/tmp"]).is_err());
    }

    #[test]
    fn an_open_path_app_takes_one_path_as_bytes() {
        let editor = Arguments::new("notepad").path();
        let path = OsString::from_vec(b"/home/person/caf\xe9.txt".to_vec());
        assert_eq!(
            editor.read([path.clone()]),
            Ok(Launch::Window(Startup {
                path: Some(PathBuf::from(path)),
                command: None,
            }))
        );
        let refusal = read(editor, &["/a", "/b"]).unwrap_err();
        assert!(refusal.contains("one path"), "{refusal}");
        assert!(
            read(editor, &["--replay"]).is_err(),
            "an option no app declared is not a path"
        );
    }

    #[test]
    fn a_directory_and_structured_argv_remain_distinct_values() {
        let terminal = Arguments::new("seedterm").path().command();
        let launch = terminal
            .read([
                OsString::from("/home/person/a folder"),
                command(br#"["/usr/bin/printf","one argument","$HOME","'quoted'"]"#),
            ])
            .unwrap();
        assert_eq!(
            launch,
            Launch::Window(Startup {
                path: Some(PathBuf::from("/home/person/a folder")),
                command: Some(vec![
                    OsString::from("/usr/bin/printf"),
                    OsString::from("one argument"),
                    OsString::from("$HOME"),
                    OsString::from("'quoted'"),
                ]),
            })
        );
    }

    #[test]
    fn malformed_or_unbounded_commands_are_rejected_before_launch() {
        let terminal = Arguments::new("seedterm").command();
        for invalid in [
            command(b"[]"),
            command(br#"[""]"#),
            command(br#"["/bin/true","contains\u0000nul"]"#),
            command(b"not json"),
        ] {
            assert!(terminal.read([invalid]).is_err());
        }
        assert!(terminal
            .read([command(&vec![b'x'; MAX_COMMAND_JSON_BYTES + 1])])
            .is_err());
        assert!(terminal
            .read([command(br#"["/bin/true"]"#), command(br#"["/bin/true"]"#)])
            .is_err());
        assert!(
            Arguments::new("notepad")
                .path()
                .read([command(br#"["/bin/true"]"#)])
                .is_err(),
            "only an app that declared commands runs one"
        );
    }
}
