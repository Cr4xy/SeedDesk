//! In-process footage shell: starts no real shell or commands (`sudo` is text; unscripted commands
//! fail the recording). Uses a Unix socket pair instead of a PTY so replies are readable in the
//! same loop turn on the recorder's clock.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

/// The variable naming the file in which the recorder describes the shell
/// (`src/compositor/footage/player.rs`, `SHELL_FILE`).
#[cfg(feature = "footage")]
pub const SPECIFICATION_VARIABLE: &str = "SEEDDESK_FOOTAGE_SHELL";
/// The variable naming where a footage app says why the recording cannot go
/// on; the recorder fails the script line being played with it.
#[cfg(feature = "footage")]
pub const FAILURE_VARIABLE: &str = "SEEDDESK_FOOTAGE_FAILURE";

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct Specification {
    pub account: String,
    pub host: String,
    pub home: PathBuf,
    /// Where in the home folder a shell starts; none is the home folder.
    #[serde(default)]
    pub directory: Option<String>,
    #[serde(default)]
    pub commands: Vec<Scripted>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct Scripted {
    /// The command line as typed, without surrounding spaces.
    pub command: String,
    /// Each line of its output and when it appears, after Enter.
    pub output: Vec<Line>,
    /// When the prompt returns, after Enter.
    pub prompt_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct Line {
    pub at_ms: u64,
    pub text: String,
}

#[cfg(feature = "footage")]
impl Specification {
    /// The recorder's description, or a shell that knows no command when it
    /// gave none: still one that starts nothing on the machine.
    pub fn from_environment() -> Result<Self, String> {
        let Some(path) = std::env::var_os(SPECIFICATION_VARIABLE) else {
            return Ok(Self {
                account: "seeddesk".into(),
                host: "seeddesk".into(),
                home: std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from),
                ..Self::default()
            });
        };
        let bytes = std::fs::read(&path)
            .map_err(|error| format!("the recording's shell cannot be read: {error}"))?;
        serde_json::from_slice(&bytes)
            .map_err(|error| format!("the recording's shell cannot be read: {error}"))
    }
}

/// Opens a sealed-shell terminal tab for footage; returned errors are shown directly in the tab.
#[cfg(feature = "footage")]
pub fn recording_terminal(
    directory: Option<&Path>,
    draft: Option<&str>,
) -> io::Result<crate::pty::Pty> {
    static SPECIFICATION: std::sync::OnceLock<Result<std::sync::Arc<Specification>, String>> =
        std::sync::OnceLock::new();
    let specification = SPECIFICATION
        .get_or_init(|| Specification::from_environment().map(std::sync::Arc::new))
        .clone()
        .map_err(io::Error::other)?;
    let failure = std::env::var_os(FAILURE_VARIABLE).map(PathBuf::from);
    crate::pty::Pty::sealed(specification, failure, directory, draft)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Escape {
    None,
    Started,
    Sequence,
    Single,
}

pub struct SealedShell {
    end: UnixStream,
    specification: std::sync::Arc<Specification>,
    failure: Option<PathBuf>,
    directory: PathBuf,
    line: Vec<u8>,
    escape: Escape,
    playing: VecDeque<(Instant, Vec<u8>)>,
    typed_ahead: Vec<u8>,
    outgoing: Vec<u8>,
    exited: bool,
}

impl SealedShell {
    /// A shell on `end`, in `directory` when it lies in the home folder, else
    /// where the recorder says shells start. Its first prompt is written at
    /// once.
    pub fn new(
        end: UnixStream,
        specification: std::sync::Arc<Specification>,
        failure: Option<PathBuf>,
        directory: Option<&Path>,
    ) -> io::Result<Self> {
        end.set_nonblocking(true)?;
        let home = specification.home.clone();
        let start = specification
            .directory
            .as_deref()
            .map_or_else(|| home.clone(), |inside| home.join(inside));
        let directory = directory
            .filter(|directory| directory.starts_with(&home))
            .map_or(start, Path::to_path_buf);
        let mut shell = Self {
            end,
            specification,
            failure,
            directory,
            line: Vec::new(),
            escape: Escape::None,
            playing: VecDeque::new(),
            typed_ahead: Vec::new(),
            outgoing: Vec::new(),
            exited: false,
        };
        shell.prompt();
        shell.send();
        Ok(shell)
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn exited(&self) -> bool {
        self.exited && self.outgoing.is_empty()
    }

    pub fn pump(&mut self, now: Instant) {
        let mut buffer = [0_u8; 4096];
        loop {
            match self.end.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    let typed = buffer[..count].to_vec();
                    self.typed(&typed, now);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        self.play(now);
        self.send();
    }

    fn running(&self) -> bool {
        !self.playing.is_empty()
    }

    fn typed(&mut self, bytes: &[u8], now: Instant) {
        for (index, &byte) in bytes.iter().enumerate() {
            if self.exited {
                return;
            }
            if self.running() {
                // As a terminal's line discipline would, Ctrl+C stops the
                // command at once; anything else waits for its prompt.
                if byte == 0x03 {
                    self.playing.clear();
                    self.typed_ahead.clear();
                    self.write(b"^C\r\n");
                    self.prompt();
                } else {
                    self.typed_ahead.push(byte);
                }
                continue;
            }
            self.key(byte, now);
            if self.running() {
                // What follows Enter is typed ahead of the command's prompt.
                self.typed_ahead.extend_from_slice(&bytes[index + 1..]);
                return;
            }
        }
    }

    fn key(&mut self, byte: u8, now: Instant) {
        match self.escape {
            Escape::Started => {
                self.escape = match byte {
                    b'[' => Escape::Sequence,
                    b'O' => Escape::Single,
                    _ => Escape::None,
                };
                return;
            }
            Escape::Sequence => {
                if (0x40..=0x7e).contains(&byte) {
                    self.escape = Escape::None;
                }
                return;
            }
            Escape::Single => {
                self.escape = Escape::None;
                return;
            }
            Escape::None => {}
        }
        match byte {
            0x1b => self.escape = Escape::Started,
            b'\r' | b'\n' => self.enter(now),
            0x7f | 0x08 => {
                if self.pop_character() {
                    self.write(b"\x08 \x08");
                }
            }
            0x03 => {
                self.line.clear();
                self.write(b"^C\r\n");
                self.prompt();
            }
            0x15 => {
                while self.pop_character() {
                    self.write(b"\x08 \x08");
                }
            }
            0x0c => {
                self.write(b"\x1b[H\x1b[2J");
                self.prompt();
                let line = self.line.clone();
                self.write(&line);
            }
            0x04 if self.line.is_empty() => {
                self.write(b"exit\r\n");
                self.exited = true;
            }
            control if control < 0x20 => {}
            printable => {
                self.line.push(printable);
                self.write(&[printable]);
            }
        }
    }

    fn pop_character(&mut self) -> bool {
        let Some(mut last) = self.line.pop() else {
            return false;
        };
        while last & 0xc0 == 0x80 {
            match self.line.pop() {
                Some(byte) => last = byte,
                None => break,
            }
        }
        true
    }

    fn enter(&mut self, now: Instant) {
        self.write(b"\r\n");
        let typed = std::mem::take(&mut self.line);
        let command = String::from_utf8_lossy(&typed).trim().to_owned();
        if command.is_empty() {
            self.prompt();
            return;
        }
        if command == "exit" {
            self.exited = true;
            return;
        }
        if command == "cd" || command.starts_with("cd ") {
            self.change_directory(command[2..].trim());
            self.prompt();
            return;
        }
        let Some(scripted) = self
            .specification
            .commands
            .iter()
            .find(|scripted| scripted.command == command)
            .cloned()
        else {
            self.fail(&format!(
                "SeedTerm's recording shell was given `{command}`, which the script names no \
                 output for: give it a `shell \"{command}\" <<END` line"
            ));
            self.write(
                format!("{command}: no output was scripted for this command\r\n").as_bytes(),
            );
            self.prompt();
            return;
        };
        for line in &scripted.output {
            let mut text = line.text.clone().into_bytes();
            text.extend_from_slice(b"\r\n");
            self.playing
                .push_back((now + Duration::from_millis(line.at_ms), text));
        }
        self.playing.push_back((
            now + Duration::from_millis(scripted.prompt_ms),
            self.prompt_bytes(),
        ));
    }

    /// `cd`, within the home folder: a recording shows no other folder of
    /// the machine, so leaving the home folder fails the recording.
    fn change_directory(&mut self, argument: &str) {
        let home = self.specification.home.clone();
        let target = match argument {
            "" | "~" => home.clone(),
            _ => {
                let relative = argument
                    .strip_prefix("~/")
                    .map(|inside| home.join(inside))
                    .unwrap_or_else(|| self.directory.join(argument));
                lexical(&relative)
            }
        };
        if !target.starts_with(&home) {
            self.fail(&format!(
                "SeedTerm's recording shell was asked to `cd {argument}`, outside the recording's \
                 home folder, which is all a recording shows"
            ));
            self.write(
                format!("cd: {argument}: outside the recording's home folder\r\n").as_bytes(),
            );
        } else if target.is_dir() {
            self.directory = target;
        } else {
            self.write(format!("bash: cd: {argument}: No such file or directory\r\n").as_bytes());
        }
    }

    fn play(&mut self, now: Instant) {
        while let Some((at, _)) = self.playing.front() {
            if *at > now {
                return;
            }
            let (_, text) = self.playing.pop_front().expect("a line is due");
            self.write(&text);
            if self.playing.is_empty() {
                let ahead = std::mem::take(&mut self.typed_ahead);
                self.typed(&ahead, now);
            }
        }
    }

    fn prompt(&mut self) {
        let prompt = self.prompt_bytes();
        self.write(&prompt);
    }

    /// The prompt Ubuntu's bash shows, with the window's title its
    /// `PROMPT_COMMAND` sets: `account@host:~/folder$ `.
    fn prompt_bytes(&self) -> Vec<u8> {
        let Specification { account, host, .. } = &*self.specification;
        let folder = self.shown_directory();
        format!(
            "\x1b]0;{account}@{host}: {folder}\x07\x1b[01;32m{account}@{host}\x1b[00m:\
             \x1b[01;34m{folder}\x1b[00m$ "
        )
        .into_bytes()
    }

    fn shown_directory(&self) -> String {
        match self.directory.strip_prefix(&self.specification.home) {
            Ok(inside) if inside.as_os_str().is_empty() => "~".into(),
            Ok(inside) => format!("~/{}", inside.display()),
            Err(_) => self.directory.display().to_string(),
        }
    }

    fn fail(&self, reason: &str) {
        if let Some(failure) = &self.failure {
            if let Err(error) = seeddesk_atomic_file::write(failure, reason.as_bytes()) {
                eprintln!("seedterm: {reason} ({error})");
            }
        } else {
            eprintln!("seedterm: {reason}");
        }
    }

    fn write(&mut self, bytes: &[u8]) {
        self.outgoing.extend_from_slice(bytes);
    }

    /// Hands the terminal as much as its socket takes now; the rest waits
    /// for the next pump, which the terminal's next read makes.
    fn send(&mut self) {
        while !self.outgoing.is_empty() {
            match self.end.write(&self.outgoing) {
                Ok(0) => return,
                Ok(written) => {
                    self.outgoing.drain(..written);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return,
            }
        }
    }
}

/// `path` with `.` and `..` worked out without asking the file system.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
#[path = "sealed_shell_tests.rs"]
mod tests;
