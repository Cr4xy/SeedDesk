//! The recording's sealed shell, driven as a terminal drives it, on a clock
//! of the test's own: what it prints and when follows from what is typed and
//! the script alone.

use super::{Line, Scripted, SealedShell, Specification};
use crate::screen::Screen;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const PRECHECK: &str = "Dependency supply-chain precheck passed: 303 exact crates.io versions";

fn specification(home: &Path) -> Specification {
    Specification {
        account: "seeddesk".into(),
        host: "seeddesk".into(),
        home: home.to_path_buf(),
        directory: Some("SeedDesk".into()),
        commands: vec![Scripted {
            command: "make build".into(),
            output: vec![
                Line {
                    at_ms: 300,
                    text: PRECHECK.into(),
                },
                Line {
                    at_ms: 2300,
                    text: "    Finished `release` profile".into(),
                },
            ],
            prompt_ms: 2600,
        }],
    }
}

struct Terminal {
    end: UnixStream,
    shell: SealedShell,
    screen: Screen,
}

impl Terminal {
    fn new(home: &Path, failure: Option<PathBuf>) -> Self {
        let (end, shell) = UnixStream::pair().unwrap();
        end.set_nonblocking(true).unwrap();
        let shell = SealedShell::new(shell, Arc::new(specification(home)), failure, None).unwrap();
        let mut terminal = Self {
            end,
            shell,
            screen: Screen::new(80, 6),
        };
        terminal.read();
        terminal
    }

    fn type_text(&mut self, text: &str, now: Instant) {
        self.end.write_all(text.as_bytes()).unwrap();
        self.shell.pump(now);
        self.read();
    }

    fn at(&mut self, now: Instant) {
        self.shell.pump(now);
        self.read();
    }

    fn read(&mut self) {
        let mut buffer = [0_u8; 4096];
        loop {
            match self.end.read(&mut buffer) {
                Ok(0) => return,
                Ok(count) => self.screen.feed(&buffer[..count]),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return,
                Err(error) => panic!("{error}"),
            }
        }
    }

    fn rows(&self) -> Vec<String> {
        (0..self.screen.rows)
            .map(|row| {
                self.screen
                    .visible_line(row)
                    .map(|line| line.text(0, line.columns()).trim_end().to_owned())
                    .unwrap_or_default()
            })
            .collect()
    }
}

fn home() -> (seeddesk_app_storage::test_support::Directory, PathBuf) {
    let (directory, path) = crate::test_support::canonical_dir("seedterm-sealed-shell");
    std::fs::create_dir_all(path.join("SeedDesk/src")).unwrap();
    (directory, path)
}

#[test]
fn it_prompts_as_the_sessions_shell_in_its_folder() {
    let (_directory, home) = home();
    let terminal = Terminal::new(&home, None);
    assert_eq!(terminal.rows()[0], "seeddesk@seeddesk:~/SeedDesk$");
    assert_eq!(
        terminal.screen.title.as_deref(),
        Some("seeddesk@seeddesk: ~/SeedDesk")
    );
}

#[test]
fn a_scripted_command_prints_its_lines_on_the_clock_it_is_given() {
    let (_directory, home) = home();
    let start = Instant::now();
    let mut terminal = Terminal::new(&home, None);
    terminal.type_text("make build", start);
    terminal.type_text("\r", start + Duration::from_millis(100));
    assert_eq!(
        terminal.rows()[0],
        "seeddesk@seeddesk:~/SeedDesk$ make build"
    );
    assert_eq!(terminal.rows()[1], "", "nothing is due yet");

    terminal.at(start + Duration::from_millis(399));
    assert_eq!(
        terminal.rows()[1],
        "",
        "the first line is due 300 ms after Enter"
    );
    terminal.at(start + Duration::from_millis(400));
    assert_eq!(terminal.rows()[1], PRECHECK);
    assert_eq!(terminal.rows()[2], "");

    terminal.at(start + Duration::from_millis(2400));
    assert_eq!(terminal.rows()[2], "    Finished `release` profile");
    assert_eq!(terminal.rows()[3], "", "the prompt is not back yet");
    terminal.at(start + Duration::from_millis(2700));
    assert_eq!(terminal.rows()[3], "seeddesk@seeddesk:~/SeedDesk$");
}

/// The same typing at the same instants shows the same screen at every
/// instant, however often the terminal looks in between.
#[test]
fn the_same_typing_plays_the_same_twice() {
    let (_directory, home) = home();
    let start = Instant::now();
    let play = |looks: u64| {
        let mut terminal = Terminal::new(&home, None);
        let mut seen = Vec::new();
        terminal.type_text("make build\r", start);
        for step in 0..=30 {
            let now = start + Duration::from_millis(step * 100);
            for _ in 0..looks {
                terminal.at(now);
            }
            seen.push(terminal.rows());
        }
        seen
    };
    assert_eq!(play(1), play(3));
}

#[test]
fn what_is_typed_while_a_command_runs_waits_for_its_prompt() {
    let (_directory, home) = home();
    let start = Instant::now();
    let mut terminal = Terminal::new(&home, None);
    terminal.type_text("make build\r", start);
    terminal.type_text("cd src", start + Duration::from_millis(500));
    assert_eq!(terminal.rows()[1], PRECHECK);
    assert_eq!(terminal.rows()[2], "", "typed ahead, not yet echoed");
    terminal.type_text("\r", start + Duration::from_millis(600));
    terminal.at(start + Duration::from_millis(2600));
    assert_eq!(
        terminal.rows()[3],
        "seeddesk@seeddesk:~/SeedDesk$ cd src",
        "taken in once the prompt is back"
    );
    assert_eq!(terminal.rows()[4], "seeddesk@seeddesk:~/SeedDesk/src$");
}

#[test]
fn control_c_stops_a_command_and_editing_keys_edit_the_line() {
    let (_directory, home) = home();
    let start = Instant::now();
    let mut terminal = Terminal::new(&home, None);
    terminal.type_text("make build\r", start);
    terminal.type_text("\x03", start + Duration::from_millis(100));
    assert_eq!(terminal.rows()[1], "^C");
    assert_eq!(terminal.rows()[2], "seeddesk@seeddesk:~/SeedDesk$");
    terminal.at(start + Duration::from_secs(5));
    assert_eq!(terminal.rows()[3], "", "nothing more of it is printed");

    // An arrow key is read and dropped; Backspace takes one character,
    // however many bytes it is.
    terminal.type_text("ls\x1b[Aö\x7f\x7fx", start + Duration::from_secs(6));
    assert_eq!(terminal.rows()[2], "seeddesk@seeddesk:~/SeedDesk$ lx");
}

#[test]
fn cd_moves_within_the_home_folder_only() {
    let (_directory, home) = home();
    let failure = home.join("failure");
    let now = Instant::now();
    let mut terminal = Terminal::new(&home, Some(failure.clone()));
    terminal.type_text("cd ..\r", now);
    assert_eq!(terminal.rows()[1], "seeddesk@seeddesk:~$");
    terminal.type_text("cd missing\r", now);
    assert_eq!(
        terminal.rows()[2],
        "bash: cd: missing: No such file or directory"
    );
    assert!(!failure.exists());
    terminal.type_text("cd ..\r", now);
    assert!(std::fs::read_to_string(&failure)
        .unwrap()
        .contains("outside the recording's home folder"));
    assert_eq!(terminal.shell.directory(), home);
}

#[test]
fn a_command_the_script_does_not_name_fails_the_recording() {
    let (_directory, home) = home();
    let failure = home.join("failure");
    let mut terminal = Terminal::new(&home, Some(failure.clone()));
    terminal.type_text("sudo make run-fast\r", Instant::now());
    let reason = std::fs::read_to_string(&failure).unwrap();
    assert!(
        reason.contains("`sudo make run-fast`") && reason.contains("shell \"sudo make run-fast\""),
        "{reason}"
    );
    assert_eq!(
        terminal.rows()[1],
        "sudo make run-fast: no output was scripted for this command"
    );
}

#[test]
fn exit_ends_the_shell() {
    let (_directory, home) = home();
    let mut terminal = Terminal::new(&home, None);
    assert!(!terminal.shell.exited());
    terminal.type_text("exit\r", Instant::now());
    assert!(terminal.shell.exited());
}

/// Through the tab's terminal: what is written reaches the shell, and its
/// answer is read back in the same read, with no program behind it.
#[test]
fn a_sealed_terminal_answers_its_tab_with_no_program_behind_it() {
    let (_directory, home) = home();
    let mut pty = crate::pty::Pty::sealed(
        Arc::new(specification(&home)),
        None,
        Some(&home.join("SeedDesk/src")),
        Some("make"),
    )
    .unwrap();
    let mut screen = Screen::new(80, 4);
    let mut buffer = [0_u8; 4096];
    let count = pty.read(&mut buffer).unwrap();
    screen.feed(&buffer[..count]);
    // The startup draft follows the first prompt, as a person's shell's.
    assert!(pty.flush_startup_input());
    pty.write(b" build").unwrap();
    let count = pty.read(&mut buffer).unwrap();
    screen.feed(&buffer[..count]);
    let line = screen.visible_line(0).unwrap();
    assert_eq!(
        line.text(0, line.columns()).trim_end(),
        "seeddesk@seeddesk:~/SeedDesk/src$ make build"
    );
    assert_eq!(pty.finished(), None);
    assert_eq!(pty.foreground_program(), None);
    assert!(pty.close_source().unwrap().is_none());
    assert!(pty.carry().is_err());
    assert_eq!(pty.working_directory(), Some(home.join("SeedDesk/src")));
}
