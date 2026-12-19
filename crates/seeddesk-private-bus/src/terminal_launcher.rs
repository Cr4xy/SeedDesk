//! The default-terminal launcher a program the desktop started can reach.
//!
//! A program that wants a terminal and does not want to choose one looks for
//! `xdg-terminal-exec` on its search path. There is no such program on this
//! machine to replace, and installing one into the person's own `bin`
//! directory behind their back would be this desktop editing their account.
//! So the launch supplies one: a directory of its own, holding a link to the
//! exact holder that is already this launch's parent, put in front of the
//! search path the launch hands its program.
//!
//! What the link resolves to is `/proc/<holder>/exe`, which is the same stable
//! route the resource opener is reached through. It names one running process
//! rather than a path anything could later replace, and it lives exactly as
//! long as the launch does.
//!
//! The launcher itself chooses nothing. It asks the active desktop to open a
//! terminal, and the desktop reads the person's current preference at that
//! moment — so a terminal chosen after a program started is the terminal that
//! program's next request opens, rather than whichever one was current when
//! its environment was built.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// Internal mode that reaches this launcher without the link, which is how a
/// hand invocation and a fixture get at it.
pub const TERMINAL_EXEC_ARGUMENT: &str = "--seeddesk-terminal-exec";
pub const TERMINAL_EXEC_PROGRAM: &str = "xdg-terminal-exec";

/// The separators a caller may put in front of the command. The convention's
/// own is `--`; `-e` is what a program written against `$TERMINAL` sends, and
/// accepting it costs nothing and makes that compatibility real.
const COMMAND_SEPARATORS: [&str; 2] = ["--", "-e"];
/// How many arguments one request carries, and how long the whole of it may
/// be. Both mirror the desktop's own bounds, so a command this refuses is a
/// command that would have been refused there.
const MAX_COMMAND_ARGUMENTS: usize = 64;
const MAX_COMMAND_BYTES: usize = 8 * 1024;

pub fn invoked_as(argv0: Option<&OsStr>) -> bool {
    argv0
        .map(Path::new)
        .and_then(Path::file_name)
        .is_some_and(|name| name == OsStr::new(TERMINAL_EXEC_PROGRAM))
}

pub fn requested_command(arguments: &[OsString]) -> Result<Vec<Vec<u8>>, String> {
    let mut arguments = arguments;
    if arguments
        .first()
        .and_then(|argument| argument.to_str())
        .is_some_and(|argument| COMMAND_SEPARATORS.contains(&argument))
    {
        arguments = &arguments[1..];
    }
    let command = arguments
        .iter()
        .map(|argument| argument.as_os_str().as_bytes().to_vec())
        .collect::<Vec<_>>();
    if command.len() > MAX_COMMAND_ARGUMENTS
        || command.iter().map(Vec::len).sum::<usize>() > MAX_COMMAND_BYTES
    {
        return Err("that command is too long to pass to a terminal".to_owned());
    }
    if command.first().is_some_and(Vec::is_empty) {
        return Err("a command argument is empty".to_owned());
    }
    Ok(command)
}

pub fn request(directory: &Path, command: &[Vec<u8>]) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "service": "open_terminal",
        "version": 1,
        "path": directory.as_os_str().as_bytes(),
        "command": command,
    }))
    .expect("serialize a bounded open-terminal request")
}

pub fn outcome(answer: &[u8]) -> Result<(), String> {
    let reply: serde_json::Value = serde_json::from_slice(answer)
        .map_err(|_| "the desktop gave an answer this launcher does not understand".to_owned())?;
    match reply.get("result").and_then(serde_json::Value::as_str) {
        Some("opened") => Ok(()),
        Some("unavailable") => Err(reply
            .get("reason")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("the desktop could not open a terminal")
            .to_owned()),
        _ => Err("the desktop gave an answer this launcher does not understand".to_owned()),
    }
}

/// PATH-prepended directory holding the terminal launcher symlink. Removed when the launch's holder
/// returns so nothing outlives the process its link names.
pub struct Provided {
    directory: PathBuf,
}

impl Provided {
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Launcher path for the optional `TERMINAL` compatibility variable. Resolves the person's
    /// current preference on every invocation so long-lived apps pick up later changes.
    pub fn program(&self) -> PathBuf {
        self.directory.join(TERMINAL_EXEC_PROGRAM)
    }
}

impl Drop for Provided {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.program());
        let _ = std::fs::remove_dir(&self.directory);
    }
}

pub fn launcher_directory(runtime: &Path, process: u32) -> PathBuf {
    runtime.join("seeddesk").join(format!("terminal-{process}"))
}

/// Prepare the launcher directory, or return None if XDG_RUNTIME_DIR is unset or symlink creation
/// fails. App launch proceeds normally without it; only terminal-without-choice is unavailable.
pub fn provide() -> Option<Provided> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|value| value.is_absolute())?;
    let process = std::process::id();
    let directory = launcher_directory(&runtime, process);
    std::fs::create_dir_all(&directory).ok()?;
    let provided = Provided { directory };
    let program = provided.program();
    let _ = std::fs::remove_file(&program);
    std::os::unix::fs::symlink(format!("/proc/{process}/exe"), &program).ok()?;
    Some(provided)
}

pub fn search_path(directory: &Path, inherited: Option<OsString>) -> OsString {
    let mut path = directory.as_os_str().to_owned();
    if let Some(inherited) = inherited.filter(|inherited| !inherited.is_empty()) {
        path.push(":");
        path.push(inherited);
    }
    path
}

pub fn run(arguments: &[OsString]) -> ! {
    let command = match requested_command(arguments) {
        Ok(command) => command,
        Err(reason) => {
            eprintln!("{TERMINAL_EXEC_PROGRAM}: {reason}");
            std::process::exit(2);
        }
    };
    let directory = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    let answer = crate::desktop_service_call(&request(&directory, &command))
        .map_err(|error| format!("{error:#}"))
        .and_then(|answer| outcome(&answer));
    match answer {
        Ok(()) => std::process::exit(0),
        Err(reason) => {
            eprintln!("{TERMINAL_EXEC_PROGRAM}: {reason}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_launcher_answers_only_to_its_own_name() {
        assert!(invoked_as(Some(OsStr::new(
            "/run/user/1000/seeddesk/terminal-7/xdg-terminal-exec"
        ))));
        assert!(invoked_as(Some(OsStr::new("xdg-terminal-exec"))));
        assert!(!invoked_as(Some(OsStr::new(
            "/var/lib/seeddesk/artifact/session-bus-holder"
        ))));
        assert!(!invoked_as(None));
    }

    #[test]
    fn the_conventions_separator_and_the_terminal_variables_are_both_accepted() {
        assert_eq!(
            requested_command(&[
                OsString::from("--"),
                OsString::from("/bin/sh"),
                OsString::from("-c"),
                OsString::from("echo hello"),
            ])
            .unwrap(),
            [b"/bin/sh".to_vec(), b"-c".to_vec(), b"echo hello".to_vec()]
        );
        assert_eq!(
            requested_command(&[OsString::from("-e"), OsString::from("/usr/bin/top")]).unwrap(),
            [b"/usr/bin/top".to_vec()]
        );
        assert_eq!(
            requested_command(&[OsString::from("/usr/bin/top")]).unwrap(),
            [b"/usr/bin/top".to_vec()]
        );
        // Nothing at all asks for a terminal and nothing in it.
        assert_eq!(requested_command(&[]).unwrap(), Vec::<Vec<u8>>::new());
        // Only the leading separator is taken off; a command's own `--` is
        // the command's business.
        assert_eq!(
            requested_command(&[
                OsString::from("--"),
                OsString::from("git"),
                OsString::from("--"),
                OsString::from("file"),
            ])
            .unwrap(),
            [b"git".to_vec(), b"--".to_vec(), b"file".to_vec()]
        );
    }

    #[test]
    fn an_empty_argument_after_the_program_is_passed_on_in_place() {
        for (input, expected) in [
            (
                vec!["--", "/usr/bin/printf", "[%s]", ""],
                vec!["/usr/bin/printf", "[%s]", ""],
            ),
            (
                vec!["-e", "/bin/sh", "-c", "", "x"],
                vec!["/bin/sh", "-c", "", "x"],
            ),
        ] {
            let input = input.into_iter().map(OsString::from).collect::<Vec<_>>();
            let expected = expected
                .into_iter()
                .map(|arg| arg.as_bytes().to_vec())
                .collect::<Vec<_>>();
            assert_eq!(requested_command(&input).unwrap(), expected);
        }
        for input in [vec![""], vec!["--", ""], vec!["", "x"]] {
            assert!(
                requested_command(&input.into_iter().map(OsString::from).collect::<Vec<_>>())
                    .is_err()
            );
        }
    }

    #[test]
    fn an_oversized_or_empty_argument_is_refused_before_the_desktop_is_asked() {
        let long = vec![OsString::from("x".repeat(MAX_COMMAND_BYTES + 1))];
        assert!(requested_command(&long).is_err());
        let many = (0..MAX_COMMAND_ARGUMENTS + 1)
            .map(|index| OsString::from(index.to_string()))
            .collect::<Vec<_>>();
        assert!(requested_command(&many).is_err());
        assert!(requested_command(&[OsString::from("")]).is_err());
    }

    #[test]
    fn the_request_carries_the_working_directorys_exact_bytes_and_the_vector() {
        let encoded = request(Path::new("/home/person/a folder"), &[b"top".to_vec()]);
        let request: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(request["service"], "open_terminal");
        assert_eq!(request["version"], 1);
        assert_eq!(request["path"], serde_json::json!(b"/home/person/a folder"));
        assert_eq!(request["command"], serde_json::json!([b"top"]));
    }

    #[test]
    fn the_desktops_refusal_is_reported_rather_than_replaced() {
        assert!(outcome(br#"{"result":"opened","version":1}"#).is_ok());
        let refused = outcome(br#"{"result":"unavailable","version":1,"reason":"No terminal."}"#)
            .unwrap_err();
        assert_eq!(refused, "No terminal.");
        assert!(outcome(b"not json").is_err());
        assert!(outcome(br#"{"result":"something else"}"#).is_err());
    }

    #[test]
    fn the_launcher_directory_stands_in_front_of_the_inherited_search_path() {
        let directory = launcher_directory(Path::new("/run/user/1000"), 42);
        assert_eq!(
            directory,
            PathBuf::from("/run/user/1000/seeddesk/terminal-42")
        );
        assert_eq!(
            search_path(&directory, Some(OsString::from("/usr/bin:/bin"))),
            OsString::from("/run/user/1000/seeddesk/terminal-42:/usr/bin:/bin")
        );
        assert_eq!(
            search_path(&directory, None),
            OsString::from("/run/user/1000/seeddesk/terminal-42")
        );
    }

    /// The link is made and removed with the launch, and it resolves to the
    /// exact process that made it rather than to a path anything could later
    /// put a different program at.
    #[test]
    fn the_link_names_the_running_holder_and_is_removed_with_it() {
        let scratch = tempfile::tempdir().expect("a scratch runtime directory");
        std::env::set_var("XDG_RUNTIME_DIR", scratch.path());
        let provided = provide().expect("the launcher directory is prepared");
        let program = provided.program();
        assert_eq!(
            std::fs::read_link(&program).unwrap(),
            PathBuf::from(format!("/proc/{}/exe", std::process::id()))
        );
        assert!(program.exists(), "the link resolves to this test binary");
        let directory = provided.directory().to_path_buf();
        drop(provided);
        assert!(!program.exists());
        assert!(!directory.exists());
    }
}
