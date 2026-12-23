//! The pseudoterminal, and the shell standing on the other end of it.
//!
//! A terminal emulator is two halves joined by one kernel object. This is that
//! object: SeedTerm holds the master end and the shell holds the slave, and
//! the line discipline between them is what turns Ctrl+C into a signal, makes
//! a password prompt stop echoing, and tells `less` how large the window is.
//!
//! Everything here is ordinary safe code except one call. Between the fork and
//! the exec the child has to leave its parent's session and take the slave as
//! its controlling terminal, and `Command::pre_exec` is the only place that
//! work can happen. [`spawn_on_terminal`] carries that one `unsafe` block and
//! states why it is sound.

use seeddesk_wait::{first_ready, Interest, Process, Wake};
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rustix::fs::OFlags;
use rustix::pty::OpenptFlags;
use rustix::termios::{LocalModes, OptionalActions, Winsize};

use crate::app_launcher::COMMAND_DIRECTORY_ENV;
use crate::tab_group::TabGroup;
use seeddesk_app_window::hosted_content::Loan;

/// Directory put on SeedTerm's PATH by the launch so SeedDesk commands (e.g. `seeddesk-action`)
/// reach the terminal (see DESKTOP_ACTIONS.md).
const DESKTOP_COMMANDS_DIRECTORY: &str = "seeddesk-commands";
const DESKTOP_COMMANDS_ENV: &str = "SEEDTERM_DESKTOP_COMMANDS";

fn desktop_commands(path: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path)
        .find(|entry| entry.file_name() == Some(OsStr::new(DESKTOP_COMMANDS_DIRECTORY)))
}

/// Invisible marker emitted just before the shell's first prompt; waiting for output after it keeps
/// the startup draft behind that prompt even when shell and SeedTerm race around the initializer.
const STARTUP_READY_SEQUENCE: &[u8] = b"\x1b]777;seedterm-startup-ready\x07";

/// CLOEXEC prevents the shell from inheriting master and blocking slave HUP if SeedTerm dies
/// without dropping.
const TERMINAL_FLAGS: OpenptFlags = OpenptFlags::RDWR
    .union(OpenptFlags::NOCTTY)
    .union(OpenptFlags::CLOEXEC);

/// Capabilities promised to programs (VT220, colour, alt-screen, mouse, 256-colour); claiming more
/// causes programs to emit sequences that draw nothing here.
pub const TERM: &str = "xterm-256color";

pub struct Pty {
    master: Option<OwnedFd>,
    /// The shell this process started, which it alone can reap. None for a
    /// shell carried in from another SeedTerm, which stays that SeedTerm's
    /// child ([`Self::adopt`]).
    child: Option<Child>,
    process: Option<Process>,
    /// The shell's process, which every SeedTerm on the desktop names alike:
    /// they share one process namespace.
    pid: u32,
    #[cfg(test)]
    reaped: Option<std::sync::mpsc::Sender<std::process::ExitStatus>>,
    /// True when opened on an exact command rather than a shell; affects `Self::foreground_program`
    /// because an exact command is foreground from start, whereas an idle shell is not.
    runs_command: bool,
    /// Where a terminal opened on one exact command was opened, which is
    /// [`Self::working_directory`]'s answer for it. Nothing for a shell.
    opened_in: Option<PathBuf>,
    /// Startup text waiting for the login shell to restore echo. It contains
    /// no line ending, so even a complete write only edits the prompt.
    initial_input: Vec<u8>,
    startup_ready_matched: usize,
    startup_ready: bool,
    initial_input_ready: bool,
    /// Set once the shell has been reaped, so it is never waited for twice.
    ended: Option<Option<i32>>,
    /// The tab's own control group, which its process started in, in a
    /// terminal opened for an agent ([`crate::tab_group`]); removed after the
    /// tab is gone. None in any other terminal.
    group: Option<TabGroup>,
    /// The token of the loan its launch made of a shell carried in from
    /// another SeedTerm ([`CarriedShell::content`]).
    content: Option<String>,
    /// In a footage recording, the shell standing on the other end instead
    /// of a program ([`crate::sealed_shell`]); the master is then its socket.
    #[cfg(any(feature = "footage", test))]
    sealed: Option<crate::sealed_shell::SealedShell>,
}

/// Captured without filesystem I/O on the window thread. A duplicated pidfd
/// fences a late cwd read against the original process ending.
pub enum DirectorySource {
    Command(PathBuf),
    Osc7 {
        path: PathBuf,
        fallback: Option<Box<DirectorySource>>,
    },
    Shell {
        pid: u32,
        process: OwnedFd,
    },
}
impl DirectorySource {
    /// Retain the same pinned source for a deliberate retry, without reading
    /// its directory or checking remote storage on the window thread.
    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(match self {
            Self::Command(path) => Self::Command(path.clone()),
            Self::Osc7 { path, fallback } => Self::Osc7 {
                path: path.clone(),
                fallback: fallback
                    .as_deref()
                    .map(Self::try_clone)
                    .transpose()?
                    .map(Box::new),
            },
            Self::Shell { pid, process } => Self::Shell {
                pid: *pid,
                process: process.as_fd().try_clone_to_owned()?,
            },
        })
    }

    pub fn resolve(self) -> Option<PathBuf> {
        match self {
            Self::Osc7 { path, fallback } => {
                if can_start_in(&path) {
                    Some(path)
                } else {
                    fallback.and_then(|source| source.resolve())
                }
            }
            other => {
                let directory = other.read()?;
                can_start_in(&directory).then_some(directory)
            }
        }
    }

    /// Reads the kernel's cwd link without checking whether a shell could start there; avoids
    /// touching the target filesystem so it stays cheap on the window thread even on remote
    /// storage.
    pub fn read(self) -> Option<PathBuf> {
        match self {
            Self::Command(path) | Self::Osc7 { path, .. } => Some(path),
            Self::Shell { pid, process } => {
                let ended = || {
                    seeddesk_wait::ready(&process, Interest::Readable, &seeddesk_wait::Now)
                        .unwrap_or(true)
                };
                if ended() {
                    return None;
                }
                let path = std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?;
                if ended() {
                    return None;
                }
                Some(path)
            }
        }
    }
}

impl Pty {
    /// Opens a PTY and starts the session shell; the private command directory exists only when
    /// SeedDesk supplied its authenticated application launcher.
    pub fn open(
        columns: u16,
        rows: u16,
        pixels: (u16, u16),
        directory: Option<&Path>,
        application_commands: Option<&Path>,
        initial_input: Option<&str>,
    ) -> io::Result<Self> {
        Self::open_with_session_commands(
            columns,
            rows,
            pixels,
            directory,
            &login_shell(),
            application_commands,
            initial_input.map(str::as_bytes),
        )
    }

    /// Opens a PTY and runs one exact argv with no login shell or text expansion; receiving half of
    /// SeedDesk's structured terminal-command launch contract.
    #[cfg(test)]
    pub fn open_command(
        columns: u16,
        rows: u16,
        directory: Option<&Path>,
        arguments: &[OsString],
    ) -> io::Result<Self> {
        Self::open_command_for(columns, rows, directory, arguments, false)
    }

    /// The same; `agent` for the tab the launch was asked for to run an agent,
    /// whose group of its own is marked as an agent's ([`crate::tab_group`]).
    #[cfg(test)]
    pub fn open_command_for(
        columns: u16,
        rows: u16,
        directory: Option<&Path>,
        arguments: &[OsString],
        agent: bool,
    ) -> io::Result<Self> {
        Self::open_command_sized(columns, rows, (0, 0), directory, arguments, agent)
    }

    /// Opens a PTY for one exact argv with explicit cell and pixel geometry.
    pub fn open_command_sized(
        columns: u16,
        rows: u16,
        pixels: (u16, u16),
        directory: Option<&Path>,
        arguments: &[OsString],
        agent: bool,
    ) -> io::Result<Self> {
        let (program, arguments) = arguments.split_first().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "the command argv is empty")
        })?;
        if program.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the command program is empty",
            ));
        }
        reaper()?;
        let master = rustix::pty::openpt(TERMINAL_FLAGS)?;
        rustix::pty::grantpt(&master)?;
        rustix::pty::unlockpt(&master)?;
        let slave = open_slave(&master)?;
        set_size(&master, columns, rows, pixels)?;

        let flags = rustix::fs::fcntl_getfl(&master)?;
        rustix::fs::fcntl_setfl(&master, flags | OFlags::NONBLOCK)?;
        let group = crate::tab_group::for_tab(agent);
        let members = group.as_ref().and_then(TabGroup::members);
        let child = spawn_command(&slave, directory, program, arguments, members)?;
        drop(slave);

        let process = match Process::of_child(&child) {
            Ok(process) => process,
            Err(error) => {
                let mut child = child;
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        };
        Ok(Self {
            master: Some(master),
            pid: child.id(),
            child: Some(child),
            process: Some(process),
            #[cfg(test)]
            reaped: None,
            runs_command: true,
            opened_in: directory.map(Path::to_path_buf),
            initial_input: Vec::new(),
            startup_ready_matched: 0,
            startup_ready: true,
            initial_input_ready: true,
            ended: None,
            content: None,
            group,
            #[cfg(any(feature = "footage", test))]
            sealed: None,
        })
    }

    #[cfg(test)]
    pub fn open_with(
        columns: u16,
        rows: u16,
        directory: Option<&Path>,
        shell: &Path,
    ) -> io::Result<Self> {
        reaper()?;
        let master = rustix::pty::openpt(TERMINAL_FLAGS)?;
        rustix::pty::grantpt(&master)?;
        rustix::pty::unlockpt(&master)?;
        let slave = open_slave(&master)?;

        // The size is set before the shell starts, so that the very first
        // prompt is drawn for the window that really exists.
        set_size(&master, columns, rows, (0, 0))?;

        let flags = rustix::fs::fcntl_getfl(&master)?;
        rustix::fs::fcntl_setfl(&master, flags | OFlags::NONBLOCK)?;
        let child = spawn(&slave, directory, shell, None, None)?;
        // Drop parent's slave fd so master reports EOF when the shell exits.
        drop(slave);

        let process = match Process::of_child(&child) {
            Ok(process) => process,
            Err(error) => {
                let mut child = child;
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        };
        Ok(Self {
            master: Some(master),
            pid: child.id(),
            child: Some(child),
            process: Some(process),
            #[cfg(test)]
            reaped: None,
            runs_command: false,
            opened_in: None,
            initial_input: Vec::new(),
            startup_ready_matched: 0,
            startup_ready: false,
            initial_input_ready: false,
            ended: None,
            content: None,
            group: None,
            #[cfg(any(feature = "footage", test))]
            sealed: None,
        })
    }

    #[cfg(test)]
    pub(crate) fn open_with_application_commands(
        columns: u16,
        rows: u16,
        directory: Option<&Path>,
        shell: &Path,
        application_commands: &Path,
        initial_input: Option<&[u8]>,
    ) -> io::Result<Self> {
        Self::open_with_session_commands(
            columns,
            rows,
            (0, 0),
            directory,
            shell,
            Some(application_commands),
            initial_input,
        )
    }

    fn open_with_session_commands(
        columns: u16,
        rows: u16,
        pixels: (u16, u16),
        directory: Option<&Path>,
        shell: &Path,
        application_commands: Option<&Path>,
        initial_input: Option<&[u8]>,
    ) -> io::Result<Self> {
        reaper()?;
        let master = rustix::pty::openpt(TERMINAL_FLAGS)?;
        rustix::pty::grantpt(&master)?;
        rustix::pty::unlockpt(&master)?;
        let slave = open_slave(&master)?;
        set_size(&master, columns, rows, pixels)?;

        // Suppress echo only for the queued initializer line, which restores echo before the
        // prompt.
        let mut attributes = rustix::termios::tcgetattr(&slave)?;
        attributes
            .local_modes
            .remove(LocalModes::ECHO | LocalModes::ECHONL);
        rustix::termios::tcsetattr(&slave, OptionalActions::Now, &attributes)?;

        let flags = rustix::fs::fcntl_getfl(&master)?;
        rustix::fs::fcntl_setfl(&master, flags | OFlags::NONBLOCK)?;
        // A tab the person opens: in a terminal opened for an agent a group of
        // its own, never marked; in any other terminal none, so it starts in
        // SeedTerm's own group.
        let group = crate::tab_group::for_tab(false);
        let members = group.as_ref().and_then(TabGroup::members);
        let mut child = spawn(&slave, directory, shell, application_commands, members)?;
        drop(slave);
        if let Err(error) = write_all(&master, shell_initializer(shell)) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }

        let process = match Process::of_child(&child) {
            Ok(process) => process,
            Err(error) => {
                let mut child = child;
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        };
        Ok(Self {
            master: Some(master),
            pid: child.id(),
            child: Some(child),
            process: Some(process),
            #[cfg(test)]
            reaped: None,
            runs_command: false,
            opened_in: None,
            initial_input: initial_input.unwrap_or_default().to_vec(),
            startup_ready_matched: 0,
            startup_ready: false,
            initial_input_ready: false,
            ended: None,
            content: None,
            group,
            #[cfg(any(feature = "footage", test))]
            sealed: None,
        })
    }

    /// Opens a recording PTY backed by a `SealedShell` socket pair (no program starts); uses
    /// `directory` only if inside the recording's home folder and types `draft` at the first
    /// prompt.
    #[cfg(any(feature = "footage", test))]
    pub fn sealed(
        specification: std::sync::Arc<crate::sealed_shell::Specification>,
        failure: Option<PathBuf>,
        directory: Option<&Path>,
        draft: Option<&str>,
    ) -> io::Result<Self> {
        let (terminal, shell) = std::os::unix::net::UnixStream::pair()?;
        terminal.set_nonblocking(true)?;
        let shell =
            crate::sealed_shell::SealedShell::new(shell, specification, failure, directory)?;
        Ok(Self {
            master: Some(OwnedFd::from(terminal)),
            child: None,
            process: None,
            pid: 0,
            #[cfg(test)]
            reaped: None,
            runs_command: false,
            opened_in: None,
            initial_input: draft.unwrap_or_default().as_bytes().to_vec(),
            startup_ready_matched: 0,
            startup_ready: true,
            initial_input_ready: true,
            ended: None,
            content: None,
            group: None,
            sealed: Some(shell),
        })
    }

    fn is_sealed(&self) -> bool {
        #[cfg(any(feature = "footage", test))]
        return self.sealed.is_some();
        #[cfg(not(any(feature = "footage", test)))]
        false
    }

    #[cfg(test)]
    pub(crate) fn wait_for_exit(&self) {
        self.process
            .as_ref()
            .unwrap()
            .wait(&seeddesk_wait::Forever)
            .unwrap();
    }

    pub fn fd(&self) -> BorrowedFd<'_> {
        self.master.as_ref().expect("owned terminal").as_fd()
    }

    pub fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        // The sealed shell answers what was typed and prints what is due on
        // the recorder's clock before the terminal reads, so it reads all of
        // it in the same turn.
        #[cfg(any(feature = "footage", test))]
        if let Some(shell) = &mut self.sealed {
            shell.pump(seeddesk_ui::clock::behaviour());
        }
        let count = rustix::io::read(self.fd(), &mut *buffer)?;
        // Wait for output after the initializer marker before writing the draft so it lands after
        // the prompt.
        if count > 0
            && !self.initial_input.is_empty()
            && self.output_reached_first_prompt(&buffer[..count])
        {
            self.initial_input_ready = true;
            self.flush_initial_input();
        }
        Ok(count)
    }

    fn output_reached_first_prompt(&mut self, bytes: &[u8]) -> bool {
        for &byte in bytes {
            if self.startup_ready {
                return true;
            }
            if byte == STARTUP_READY_SEQUENCE[self.startup_ready_matched] {
                self.startup_ready_matched += 1;
                if self.startup_ready_matched == STARTUP_READY_SEQUENCE.len() {
                    self.startup_ready = true;
                }
            } else {
                self.startup_ready_matched = usize::from(byte == STARTUP_READY_SEQUENCE[0]);
            }
        }
        false
    }

    fn flush_initial_input(&mut self) {
        if self.initial_input.is_empty() {
            return;
        }
        loop {
            match rustix::io::write(self.fd(), &self.initial_input) {
                Ok(0) => return,
                Ok(written) => {
                    self.initial_input
                        .drain(..written.min(self.initial_input.len()));
                    if self.initial_input.is_empty() {
                        return;
                    }
                }
                Err(rustix::io::Errno::INTR) => {}
                Err(_) => return,
            }
        }
    }

    /// Flush the initial draft before any input typed while startup was
    /// pending. Until the first prompt is observed, leave that input queued
    /// in the tab rather than submitting it ahead of the draft.
    pub fn flush_startup_input(&mut self) -> bool {
        if self.initial_input_ready {
            self.flush_initial_input();
        }
        self.accepts_input()
    }

    /// Whether ordinary queued input can follow the prepared draft.
    pub fn accepts_input(&self) -> bool {
        self.initial_input.is_empty()
    }

    /// Only advertise startup write readiness after the prompt arrives; polling master writability
    /// earlier spins.
    pub fn has_startup_write(&self) -> bool {
        self.initial_input_ready && !self.initial_input.is_empty()
    }

    pub fn write(&self, bytes: &[u8]) -> io::Result<usize> {
        Ok(rustix::io::write(self.fd(), bytes)?)
    }

    #[cfg(test)]
    pub fn resize(&self, columns: u16, rows: u16) {
        self.resize_pixels(columns, rows, (0, 0));
    }

    pub fn resize_pixels(&self, columns: u16, rows: u16, pixels: (u16, u16)) {
        // A window that has been made too small to hold one cell is reported
        // as one cell rather than as zero, because zero means "unknown" to
        // every program that reads it.
        let _ = set_size(self.fd(), columns, rows, pixels);
    }

    /// Returns the foreground process group's name when it differs from the shell (or always for
    /// exact-command tabs). Uses `tcgetpgrp` and `/proc`; a group whose `/proc` entry disappeared
    /// mid-read still reports as a program.
    #[must_use]
    pub fn foreground_program(&self) -> Option<String> {
        if self.ended.is_some() || self.is_sealed() {
            return None;
        }
        // Linux answers this on the master end by asking the slave, which is
        // what makes it readable from the terminal rather than from inside
        // the session the shell leads.
        let group = rustix::termios::tcgetpgrp(self.fd())
            .ok()?
            .as_raw_nonzero()
            .get();
        if !self.runs_command && group == cast_pid(self.pid) {
            return None;
        }
        Some(program_name(group).unwrap_or_else(|| "A program".to_owned()))
    }

    /// Returns the shell's own cwd (not a child program's) or `opened_in` for exact-command tabs,
    /// returning `None` if a new shell could no longer start there.
    #[must_use]
    #[cfg(test)]
    pub fn working_directory(&self) -> Option<PathBuf> {
        self.directory_source().ok().flatten()?.resolve()
    }

    /// Reads the shell's cwd (never a child's) without checking directory accessibility—deferred to
    /// reopen time on a worker—for saving window state without blocking the window thread.
    #[must_use]
    pub fn current_directory(&self) -> Option<PathBuf> {
        self.directory_source().ok().flatten()?.read()
    }

    pub fn close_source(&self) -> io::Result<Option<crate::close_job::Source>> {
        if self.ended.is_some() || self.is_sealed() {
            return Ok(None);
        }
        Ok(Some(crate::close_job::Source {
            pid: self.pid,
            process: self
                .process
                .as_ref()
                .expect("owned process")
                .as_fd()
                .try_clone_to_owned()?,
            master: self.fd().try_clone_to_owned()?,
            command: self.runs_command,
        }))
    }

    pub fn directory_source(&self) -> io::Result<Option<DirectorySource>> {
        if self.ended.is_some() {
            return Ok(None);
        }
        #[cfg(any(feature = "footage", test))]
        if let Some(shell) = &self.sealed {
            return Ok(Some(DirectorySource::Command(
                shell.directory().to_path_buf(),
            )));
        }
        if self.runs_command {
            return Ok(self.opened_in.clone().map(DirectorySource::Command));
        }
        Ok(Some(DirectorySource::Shell {
            pid: self.pid,
            process: self
                .process
                .as_ref()
                .expect("owned process")
                .as_fd()
                .try_clone_to_owned()?,
        }))
    }

    pub fn finished(&mut self) -> Option<Option<i32>> {
        if let Some(status) = self.ended {
            return Some(status);
        }
        #[cfg(any(feature = "footage", test))]
        if let Some(shell) = &self.sealed {
            if shell.exited() {
                self.ended = Some(Some(0));
            }
            return self.ended;
        }
        let Some(child) = self.child.as_mut() else {
            // A carried-in shell is another SeedTerm's to reap. Its pidfd
            // still says when it has ended, which is all a tab needs.
            let ended = self
                .process
                .as_ref()
                .map_or(Ok(true), Process::ended)
                .unwrap_or(true);
            if ended {
                self.ended = Some(None);
            }
            return self.ended;
        };
        match child.try_wait() {
            Ok(Some(status)) => {
                let ended = Some(status.code());
                self.ended = Some(ended.flatten());
                self.ended
            }
            // A shell that cannot be waited for is a shell that is gone.
            Err(_) => {
                self.ended = Some(None);
                self.ended
            }
            Ok(None) => None,
        }
    }
}

/// A running shell's half of a tab carried to another SeedTerm: its
/// terminal, its pinned process, and the little this side knows about where
/// it is in starting up.
pub struct CarriedShell {
    pub master: OwnedFd,
    pub process: OwnedFd,
    pub state: Vec<u8>,
    /// Hosted-content token identifying the launch that started a carried-in shell so its programs
    /// can use the clipboard there via `Loan`; `None` while local or if unavailable.
    pub content: Option<String>,
}

impl Pty {
    #[must_use]
    pub fn hosted_content(&self) -> Option<&str> {
        self.content.as_deref().filter(|_| self.ended.is_none())
    }

    /// Duplicates descriptors for another SeedTerm to adopt without releasing ownership here until
    /// `Self::let_go` is called.
    pub fn carry(&self) -> io::Result<CarriedShell> {
        if self.is_sealed() {
            return Err(io::Error::other(
                "a recording's tab stays in the window its shell started in",
            ));
        }
        let (Some(master), Some(process)) = (self.master.as_ref(), self.process.as_ref()) else {
            return Err(io::Error::other("the shell has already ended"));
        };
        let mut out = crate::wire::Writer::default();
        out.u32(self.pid);
        out.bool(self.runs_command);
        out.option(self.opened_in.as_deref(), |out, path| {
            out.bytes(path.as_os_str().as_encoded_bytes());
        });
        out.bytes(&self.initial_input);
        out.usize(self.startup_ready_matched);
        out.bool(self.startup_ready);
        out.bool(self.initial_input_ready);
        Ok(CarriedShell {
            master: master.try_clone()?,
            process: process.as_fd().try_clone_to_owned()?,
            state: out.into_bytes(),
            content: self.content.clone(),
        })
    }

    /// Detaches this terminal without SIGHUP after handoff; keeps reaping the child and stays alive
    /// until exit (`finish_retirements`) because its session bus, display, and runtime belong to
    /// this launch, holding `loan` until exit.
    pub fn let_go(mut self, loan: Option<Loan>) {
        let master = self.master.take();
        let process = self.process.take();
        let child = self.child.take();
        let group = self.group.take();
        drop(master);
        match (process, child) {
            (Some(process), Some(child)) if self.ended.is_none() => {
                let shell = RetiringShell {
                    child: Some(child),
                    process,
                    _master: None,
                    _group: group,
                    hangup: None,
                    loan,
                    observation_retry: None,
                    reported_observation_error: false,
                    #[cfg(test)]
                    reaped: self.reaped.take(),
                };
                if let Ok(reaper) = reaper() {
                    reaper.retire(shell);
                }
            }
            _ => {
                if let (Some(group), Ok(reaper)) = (group, reaper()) {
                    reaper.retire_group(group);
                }
            }
        }
    }

    /// Adopts a `CarriedShell` from another SeedTerm: takes over PTY I/O and close-time SIGHUP
    /// while the originating SeedTerm remains parent and reaper.
    pub fn adopt(carried: CarriedShell) -> io::Result<Self> {
        let CarriedShell {
            master,
            process,
            state,
            content,
        } = carried;
        let damaged =
            |error: crate::wire::Malformed| io::Error::new(io::ErrorKind::InvalidData, error);
        reaper()?;
        let mut input = crate::wire::Reader::new(&state);
        let pid = input.u32().map_err(damaged)?;
        let runs_command = input.bool().map_err(damaged)?;
        let opened_in = input
            .option(|input| Ok(PathBuf::from(OsString::from_vec(input.bytes()?.to_vec()))))
            .map_err(damaged)?;
        let initial_input = input.bytes().map_err(damaged)?.to_vec();
        let startup_ready_matched = input.usize().map_err(damaged)?;
        let startup_ready = input.bool().map_err(damaged)?;
        let initial_input_ready = input.bool().map_err(damaged)?;
        input.finish().map_err(damaged)?;
        if startup_ready_matched > STARTUP_READY_SEQUENCE.len() || cast_pid(pid) <= 0 {
            return Err(damaged(crate::wire::Malformed("a shell that cannot be")));
        }
        Ok(Self {
            master: Some(master),
            child: None,
            process: Some(Process::from_pidfd(process)),
            content,
            pid,
            #[cfg(test)]
            reaped: None,
            runs_command,
            opened_in,
            initial_input,
            startup_ready_matched,
            startup_ready,
            initial_input_ready,
            ended: None,
            group: None,
            #[cfg(any(feature = "footage", test))]
            sealed: None,
        })
    }
}

/// Give shells two seconds to forward the hangup and end their own jobs.
/// No descendant enumeration: disowned and nohup jobs retain shell semantics.
const HANGUP_GRACE: Duration = Duration::from_secs(2);
const HANGUP_RETRY: Duration = Duration::from_millis(100);

struct Hangup {
    kill_at: Instant,
    retry_at: Instant,
    killed: bool,
}

impl Hangup {
    fn new(now: Instant) -> Self {
        Self {
            kill_at: now + HANGUP_GRACE,
            retry_at: now + HANGUP_RETRY,
            killed: false,
        }
    }

    fn due_signal(&mut self, now: Instant) -> Option<rustix::process::Signal> {
        if self.killed {
            None
        } else if now >= self.kill_at {
            self.killed = true;
            Some(rustix::process::Signal::KILL)
        } else if now >= self.retry_at {
            self.retry_at = now + HANGUP_RETRY;
            Some(rustix::process::Signal::HUP)
        } else {
            None
        }
    }

    fn deadline(&self) -> Option<Instant> {
        (!self.killed).then_some(self.retry_at.min(self.kill_at))
    }
}

struct RetiringShell {
    /// The shell when this process is its parent, reaped once it ends. A
    /// carried-in shell has none here: its own SeedTerm reaps it, and this
    /// one only waits for it to end.
    child: Option<Child>,
    process: Process,
    // Keep master open until reaped; closing it early can turn prompt reads into EOF before Bash
    // forwards HUP.
    _master: Option<OwnedFd>,
    /// Dropped after the shell is reaped, which removes the tab's group
    /// unless work the tab detached still runs in it.
    _group: Option<TabGroup>,
    /// The hangup's grace, for a shell whose tab closed. None for a shell
    /// whose tab was carried to another SeedTerm: it is still in use there,
    /// and this process only waits to reap it.
    hangup: Option<Hangup>,
    /// What lets its programs use the clipboard from the SeedTerm its tab was
    /// carried to, given up once the shell has ended.
    loan: Option<Loan>,
    observation_retry: Option<Instant>,
    reported_observation_error: bool,
    #[cfg(test)]
    reaped: Option<std::sync::mpsc::Sender<std::process::ExitStatus>>,
}

/// Counts accepted work even after the worker has taken it out of the queue.
struct Retirements<T> {
    waiting: Mutex<Vec<T>>,
    pending: Mutex<usize>,
    done: Condvar,
}

impl<T> Retirements<T> {
    fn new() -> Self {
        Self {
            waiting: Mutex::new(Vec::new()),
            pending: Mutex::new(0),
            done: Condvar::new(),
        }
    }

    fn publish(&self, item: T) {
        *self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) += 1;
        self.waiting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(item);
    }

    fn take(&self, local: &mut Vec<T>) {
        local.append(
            &mut self
                .waiting
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    }

    /// Call only after the reaped children and their masters have been dropped.
    fn completed(&self, count: usize) {
        if count == 0 {
            return;
        }
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *pending -= count;
        if *pending == 0 {
            self.done.notify_all();
        }
    }

    fn finish(&self) {
        let pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        drop(
            self.done
                .wait_while(pending, |pending| *pending != 0)
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    }
}

struct Reaper {
    retirements: Retirements<RetiringShell>,
    /// Removed on the reaper thread because cgroup removal blocks on the kernel's group-tree lock.
    groups: Mutex<Vec<TabGroup>>,
    wake: Wake,
}

static REAPER: OnceLock<Result<Arc<Reaper>, io::Error>> = OnceLock::new();

/// Wait only after all PTYs and asynchronous startup producers have gone.
/// The windows are already destroyed, so the existing grace runs invisibly.
pub fn finish_retirements() {
    if let Some(Ok(reaper)) = REAPER.get() {
        reaper.retirements.finish();
    }
}

fn reaper() -> io::Result<&'static Arc<Reaper>> {
    REAPER
        .get_or_init(|| {
            let reaper = Arc::new(Reaper {
                retirements: Retirements::new(),
                groups: Mutex::new(Vec::new()),
                wake: Wake::new()?,
            });
            let worker = Arc::clone(&reaper);
            std::thread::Builder::new()
                .name("seedterm-shell-reaper".to_owned())
                .spawn(move || worker.run())?;
            Ok(reaper)
        })
        .as_ref()
        .map_err(|error| io::Error::new(error.kind(), error.to_string()))
}

impl Reaper {
    fn retire(&self, shell: RetiringShell) {
        self.retirements.publish(shell);
        let _ = self.wake.wake();
    }

    fn retire_group(&self, group: TabGroup) {
        self.groups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(group);
        let _ = self.wake.wake();
    }

    fn run(&self) {
        let mut shells: Vec<RetiringShell> = Vec::new();
        loop {
            // Clear before taking the queue: concurrent retirements are either
            // taken here or leave the wake readable for the next wait.
            let _ = self.wake.clear();
            self.retirements.take(&mut shells);
            // Taken out first, so the window's thread queueing a group never
            // waits on a removal.
            let emptied = std::mem::take(
                &mut *self
                    .groups
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            drop(emptied);
            let now = Instant::now();
            let before = shells.len();
            shells.retain_mut(|shell| {
                // A desktop that has gone takes the loan with it.
                if shell
                    .loan
                    .as_mut()
                    .is_some_and(|loan| loan.attend().is_err())
                {
                    shell.loan = None;
                }
                if shell.observation_retry.is_some_and(|at| at > now) {
                    return true;
                }
                let mut reap = || match shell.child.as_mut() {
                    Some(child) => child.wait().map(Some),
                    None => Ok(None),
                };
                let ended = shell.process.ended();
                let step = match shell.hangup.as_mut() {
                    Some(hangup) => retirement_step(hangup, now, ended, reap, |signal| {
                        let _ = rustix::process::pidfd_send_signal(&shell.process, signal);
                    }),
                    None => match ended {
                        Ok(true) => reap().map(Some),
                        Ok(false) => Ok(None),
                        Err(error) => Err(error),
                    },
                };
                match step {
                    Ok(Some(_status)) => {
                        #[cfg(test)]
                        if let (Some(reaped), Some(status)) = (shell.reaped.take(), _status) {
                            let _ = reaped.send(status);
                        }
                        return false;
                    }
                    Ok(None) => shell.observation_retry = None,
                    Err(error) => {
                        if !shell.reported_observation_error {
                            eprintln!("seedterm: could not collect a closing shell: {error}");
                            shell.reported_observation_error = true;
                        }
                        // Retry wait errors on a readable pidfd without dropping ownership,
                        // spinning, or extending HUP/KILL grace.
                        let retry = now + HANGUP_RETRY;
                        shell.observation_retry = Some(
                            shell
                                .hangup
                                .as_ref()
                                .and_then(Hangup::deadline)
                                .map_or(retry, |at| at.min(retry)),
                        );
                    }
                }
                true
            });
            self.retirements.completed(before - shells.len());
            let deadline = shells
                .iter()
                .filter_map(|shell| {
                    shell
                        .observation_retry
                        .or_else(|| shell.hangup.as_ref().and_then(Hangup::deadline))
                })
                .min();
            let mut watched = vec![(self.wake.as_fd(), Interest::Readable)];
            watched.extend(
                shells
                    .iter()
                    .filter(|shell| shell.observation_retry.is_none())
                    .map(|shell| (shell.process.as_fd(), Interest::Readable)),
            );
            watched.extend(
                shells
                    .iter()
                    .filter_map(|shell| shell.loan.as_ref())
                    .map(|loan| (loan.as_fd(), Interest::Readable)),
            );
            let _ = first_ready(&watched, &|| {
                deadline.map_or(Some(Duration::MAX), |at| {
                    at.checked_duration_since(Instant::now())
                })
            });
        }
    }
}

/// One retirement turn, with process observations injected for deterministic
/// tests. Only a successful reap completes ownership; observation errors still
/// allow the already-promised signal escalation.
fn retirement_step<Reaped>(
    hangup: &mut Hangup,
    now: Instant,
    ended: io::Result<bool>,
    reap: impl FnOnce() -> io::Result<Reaped>,
    signal: impl FnOnce(rustix::process::Signal),
) -> io::Result<Option<Reaped>> {
    let outcome = match ended {
        Ok(true) => reap().map(Some),
        Ok(false) => Ok(None),
        Err(error) => Err(error),
    };
    if !matches!(outcome, Ok(Some(_))) {
        // Retry HUP within the original grace because Bash/Readline can defer HUP during prompt
        // init.
        if let Some(due) = hangup.due_signal(now) {
            signal(due);
        }
    }
    outcome
}

impl Pty {
    fn retiring_shell(&mut self) -> Option<RetiringShell> {
        if self.ended.is_some() {
            return None;
        }
        let process = self.process.take()?;
        let child = self.child.take();
        // Signals only the shell's pgrp so shell HUP forwarding stops normal jobs while preserving
        // detached jobs; works for carried-in shells too (same user account), with only reaping
        // left to the parent SeedTerm.
        if let Some(pid) = rustix::process::Pid::from_raw(cast_pid(self.pid)) {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::HUP);
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::CONT);
        }
        Some(RetiringShell {
            child,
            process,
            _master: self.master.take(),
            _group: self.group.take(),
            hangup: Some(Hangup::new(Instant::now())),
            loan: None,
            observation_retry: None,
            reported_observation_error: false,
            #[cfg(test)]
            reaped: self.reaped.take(),
        })
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        if let Some(shell) = self.retiring_shell() {
            reaper().expect("reaper started before shell").retire(shell);
        } else if let Some(group) = self.group.take() {
            reaper()
                .expect("reaper started before shell")
                .retire_group(group);
        }
    }
}

fn cast_pid(id: u32) -> i32 {
    i32::try_from(id).unwrap_or(0)
}

/// Reads the pgrp leader's kernel `comm` strictly for display in user close prompts; never used to
/// identify or reach a process.
fn program_name(group: i32) -> Option<String> {
    let text = std::fs::read_to_string(format!("/proc/{group}/comm")).ok()?;
    let name = text.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

/// Checks that `directory` still exists and is enterable (`EXEC_OK`), because Linux's cwd link
/// outlives unlinked (` (deleted)`) or chmodded directories where a new shell would fail.
fn can_start_in(directory: &Path) -> bool {
    directory.is_absolute()
        && directory.is_dir()
        && rustix::fs::access(directory, rustix::fs::Access::EXEC_OK).is_ok()
}

fn set_size(master: impl AsFd, columns: u16, rows: u16, pixels: (u16, u16)) -> io::Result<()> {
    let size = Winsize {
        ws_row: rows.max(1),
        ws_col: columns.max(1),
        ws_xpixel: pixels.0,
        ws_ypixel: pixels.1,
    };
    Ok(rustix::termios::tcsetwinsize(master, size)?)
}

/// Opens the slave via `TIOCGPTPEER` to avoid path-opening races; falls back to querying and
/// opening the pts path when the kernel (<2017) or `devpts` refuses it.
fn open_slave(master: &OwnedFd) -> io::Result<OwnedFd> {
    match rustix::pty::ioctl_tiocgptpeer(master, TERMINAL_FLAGS) {
        Ok(slave) => Ok(slave),
        Err(_) => {
            let name = rustix::pty::ptsname(master, Vec::new())?;
            let path = PathBuf::from(OsString::from_vec(name.into_bytes()));
            Ok(rustix::fs::open(
                path,
                OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
                rustix::fs::Mode::empty(),
            )?)
        }
    }
}

/// Start the session's shell with `slave` as its whole world.
///
/// This is the one place in SeedTerm that writes `unsafe`. The package denies
/// it everywhere else, so the exception is here, named, and one call wide.
#[allow(unsafe_code)]
fn spawn(
    slave: &OwnedFd,
    directory: Option<&Path>,
    shell: &Path,
    application_commands: Option<&Path>,
    members: Option<std::fs::File>,
) -> io::Result<Child> {
    let mut command = Command::new(shell);

    // Prefixing `argv[0]` with `-` requests a login shell so the user's profile restores their
    // `PATH`, compensating for SeedDesk's intentionally minimal app-launch environment.
    let mut argument_zero = OsString::from("-");
    argument_zero.push(shell.file_name().unwrap_or(OsStr::new("sh")));
    command.arg0(argument_zero);

    command.env("SHELL", shell);
    spawn_on_terminal(command, slave, directory, application_commands, members)
}

fn spawn_command(
    slave: &OwnedFd,
    directory: Option<&Path>,
    program: &OsStr,
    arguments: &[OsString],
    members: Option<std::fs::File>,
) -> io::Result<Child> {
    let mut command = Command::new(program);
    command.args(arguments);
    spawn_on_terminal(command, slave, directory, None, members)
}

/// Put one prepared process on the slave as a new controlling-terminal
/// session, in the tab's group when `members` is that group's member list.
/// Shell-specific login setup happens before this shared boundary; direct
/// commands reach it as their original argv.
#[allow(unsafe_code)]
fn spawn_on_terminal(
    mut command: Command,
    slave: &OwnedFd,
    directory: Option<&Path>,
    application_commands: Option<&Path>,
    members: Option<std::fs::File>,
) -> io::Result<Child> {
    command
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave.try_clone()?))
        .env("TERM", TERM)
        // A program deciding whether it may use direct colour reads this and
        // nothing else; SeedTerm draws exactly the colour it is given.
        .env("COLORTERM", "truecolor")
        .env("TERM_PROGRAM", "SeedTerm")
        // The window's size reaches programs through the line discipline,
        // where it stays true across a resize. An inherited pair of variables
        // would be a stale copy of it the moment the window is dragged.
        .env_remove("COLUMNS")
        .env_remove("LINES")
        // What this launch was for is SeedTerm's to act on, once; a program
        // in a tab, a SeedTerm it starts among them, was asked for nothing.
        .env_remove(crate::tab_group::PURPOSE_ENV);
    if let Some(application_commands) = application_commands {
        command.env(COMMAND_DIRECTORY_ENV, application_commands);
    } else {
        command.env_remove(COMMAND_DIRECTORY_ENV);
    }
    match std::env::var_os("PATH")
        .as_deref()
        .and_then(desktop_commands)
    {
        Some(desktop) => command.env(DESKTOP_COMMANDS_ENV, desktop),
        None => command.env_remove(DESKTOP_COMMANDS_ENV),
    };
    if let Some(directory) = directory {
        command.current_dir(directory);
    }

    // SAFETY: between the fork and the exec only async-signal-safe calls are
    // allowed, because the child holds a copy of a memory image whose locks
    // may have been held by threads that do not exist in it. `setsid`, one
    // `ioctl` and one `write` are plain system calls, and nothing here
    // allocates, takes a lock, or touches anything the parent owns but the
    // member list it handed over. File descriptor 0 is already the slave: the
    // standard library installs the child's standard streams before it runs
    // these closures.
    unsafe {
        command.pre_exec(move || {
            // Enter the tab's group before anything else runs, so all the tab
            // starts is born there. A group that refuses leaves the tab where
            // SeedTerm is: it still starts, as an ordinary tab.
            if let Some(members) = &members {
                let _ = rustix::io::write(members, b"0");
            }
            rustix::process::setsid()?;
            // Take the slave as the controlling terminal. Without it there is
            // no foreground process group, so Ctrl+C reaches nothing, job
            // control is off, and every program that opens `/dev/tty` fails.
            rustix::process::ioctl_tiocsctty(std::io::stdin())?;
            Ok(())
        });
    }

    command.spawn()
}

/// Append command dirs at the end of PATH so same-named installed tools are not shadowed.
/// A leading space keeps the internal initializer line out of shell history in shells that
/// honour `ignorespace` / `HIST_IGNORE_SPACE` (bash, zsh, fish).
fn shell_initializer(shell: &Path) -> &'static [u8] {
    // Each form begins with [`POSIX_PATH`] or [`FISH_PATH`] written out, so
    // the line the shell reads is one literal (the VM harness executes the
    // Bash form as written).
    if shell.file_name() == Some(OsStr::new("fish")) {
        b" if test -n \"$SEEDTERM_DESKTOP_COMMANDS\"; and not contains -- \"$SEEDTERM_DESKTOP_COMMANDS\" $PATH; set -gx PATH $PATH \"$SEEDTERM_DESKTOP_COMMANDS\"; end; if test -n \"$SEEDTERM_APPLICATION_COMMANDS\"; set -gx PATH $PATH \"$SEEDTERM_APPLICATION_COMMANDS\"; end; stty echo -echonl; printf '\\r\\033[2K\\033[1A\\r\\033[2K\\033]777;seedterm-startup-ready\\007'\n"
    } else if matches!(
        shell.file_name(),
        Some(name)
            if ["bash", "zsh", "ksh", "ksh93", "mksh"]
                .iter()
                .any(|editor| name == OsStr::new(editor))
    ) {
        // Interactive line editors advance a row on Enter even with ECHO off, so move up one row
        // before clearing.
        b" if test -n \"$SEEDTERM_DESKTOP_COMMANDS\"; then case \":$PATH:\" in *\":$SEEDTERM_DESKTOP_COMMANDS:\"*) ;; *) PATH=\"${PATH:+$PATH:}$SEEDTERM_DESKTOP_COMMANDS\";; esac; fi; if test -n \"$SEEDTERM_APPLICATION_COMMANDS\"; then PATH=\"${PATH:+$PATH:}$SEEDTERM_APPLICATION_COMMANDS\"; fi; export PATH; stty echo -echonl; printf '\\r\\033[2K\\033[1A\\r\\033[2K\\033]777;seedterm-startup-ready\\007'\n"
    } else {
        b" if test -n \"$SEEDTERM_DESKTOP_COMMANDS\"; then case \":$PATH:\" in *\":$SEEDTERM_DESKTOP_COMMANDS:\"*) ;; *) PATH=\"${PATH:+$PATH:}$SEEDTERM_DESKTOP_COMMANDS\";; esac; fi; if test -n \"$SEEDTERM_APPLICATION_COMMANDS\"; then PATH=\"${PATH:+$PATH:}$SEEDTERM_APPLICATION_COMMANDS\"; fi; export PATH; stty echo -echonl; printf '\\r\\033[2K\\033]777;seedterm-startup-ready\\007'\n"
    }
}

/// How a POSIX shell's `PATH` is completed: SeedDesk's commands unless the
/// login files kept them, then the terminal's application commands.
#[cfg(test)]
const POSIX_PATH: &str = " if test -n \"$SEEDTERM_DESKTOP_COMMANDS\"; then case \":$PATH:\" in *\":$SEEDTERM_DESKTOP_COMMANDS:\"*) ;; *) PATH=\"${PATH:+$PATH:}$SEEDTERM_DESKTOP_COMMANDS\";; esac; fi; if test -n \"$SEEDTERM_APPLICATION_COMMANDS\"; then PATH=\"${PATH:+$PATH:}$SEEDTERM_APPLICATION_COMMANDS\"; fi; export PATH; ";
#[cfg(test)]
const FISH_PATH: &str = " if test -n \"$SEEDTERM_DESKTOP_COMMANDS\"; and not contains -- \"$SEEDTERM_DESKTOP_COMMANDS\" $PATH; set -gx PATH $PATH \"$SEEDTERM_DESKTOP_COMMANDS\"; end; if test -n \"$SEEDTERM_APPLICATION_COMMANDS\"; set -gx PATH $PATH \"$SEEDTERM_APPLICATION_COMMANDS\"; end; ";

fn write_all(fd: &OwnedFd, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        match rustix::io::write(fd, bytes) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "the shell took none of its initialization",
                ))
            }
            Ok(written) => bytes = &bytes[written..],
            Err(error) if error == rustix::io::Errno::INTR => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// Selects the shell: `$SHELL` (not set by SeedDesk), then `/etc/passwd`, falling back to `/bin/sh`
/// rather than failing so the terminal remains usable on unusual configs.
fn login_shell() -> PathBuf {
    if let Some(shell) = std::env::var_os("SHELL") {
        if !shell.is_empty() {
            return PathBuf::from(shell);
        }
    }
    passwd_shell().unwrap_or_else(|| PathBuf::from("/bin/sh"))
}

fn passwd_shell() -> Option<PathBuf> {
    let uid = rustix::process::getuid().as_raw().to_string();
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    passwd_shell_of(&passwd, &uid)
}

fn passwd_shell_of(passwd: &str, uid: &str) -> Option<PathBuf> {
    for line in passwd.lines() {
        let mut fields = line.split(':');
        let (_name, _password, entry) = (fields.next()?, fields.next()?, fields.next()?);
        if entry != uid {
            continue;
        }
        let shell = fields.nth(3)?;
        if !shell.is_empty() {
            return Some(PathBuf::from(shell));
        }
    }
    None
}

#[cfg(test)]
#[path = "pty_tests.rs"]
mod tests;

/// End-to-end tests running a real shell through a real PTY into SeedTerm's parser/screen, proving
/// real shell bytes match the unit tests' handwritten fixtures.
#[cfg(test)]
#[path = "pty_chain_tests.rs"]
mod chain;

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn shell_initializers_start_with_space_to_avoid_history_pollution() {
        for sh in ["/bin/sh", "/bin/bash", "/usr/bin/zsh", "/usr/bin/fish"] {
            assert!(
                shell_initializer(Path::new(sh)).starts_with(b" "),
                "{sh} initializer must start with a leading space"
            );
        }
    }

    #[test]
    fn open_command_sized_and_resize_pixels_report_pixel_dimensions() {
        let pty = Pty::open_command_sized(
            80,
            24,
            (640, 384),
            Some(Path::new("/")),
            &[OsString::from("/bin/true")],
            false,
        )
        .unwrap();
        let initial = rustix::termios::tcgetwinsize(pty.fd()).unwrap();
        assert_eq!(
            (
                initial.ws_col,
                initial.ws_row,
                initial.ws_xpixel,
                initial.ws_ypixel
            ),
            (80, 24, 640, 384)
        );
        pty.resize_pixels(100, 30, (800, 480));
        let resized = rustix::termios::tcgetwinsize(pty.fd()).unwrap();
        assert_eq!(
            (
                resized.ws_col,
                resized.ws_row,
                resized.ws_xpixel,
                resized.ws_ypixel
            ),
            (100, 30, 800, 480)
        );
    }
}
