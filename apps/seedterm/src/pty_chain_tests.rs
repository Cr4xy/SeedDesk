//! A real shell writing through a real pseudoterminal into SeedTerm's own
//! parser and screen.
use super::Pty;
use crate::colour::Colour;
use crate::screen::Screen;
use std::io::ErrorKind;
use std::path::Path;
use std::time::{Duration, Instant};

use seeddesk_wait::{ready, Interest};

/// Keep only this fixture's bytes and process facts, and print them only when
/// one of the unchanged screen assertions fails after the shell is retired.
struct ObservedScreen {
    screen: Screen,
    shell: String,
    executable: String,
    raw: Vec<u8>,
    omitted: usize,
    terminal_result: String,
    child_result: String,
}

impl std::ops::Deref for ObservedScreen {
    type Target = Screen;

    fn deref(&self) -> &Screen {
        &self.screen
    }
}

impl Drop for ObservedScreen {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "PTY fixture failure: shell={}, executable={}, terminal={}, child={}; \
                 raw={:?}, omitted_bytes={}",
                self.shell,
                self.executable,
                self.terminal_result,
                self.child_result,
                self.raw,
                self.omitted
            );
        }
    }
}

fn run(command: &str, columns: usize, rows: usize) -> ObservedScreen {
    let shell = Path::new("/bin/sh");
    let mut pty = Pty::open_with(
        u16::try_from(columns).expect("a test window"),
        u16::try_from(rows).expect("a test window"),
        Some(Path::new("/")),
        shell,
    )
    .expect("a pseudoterminal");
    let executable = format!(
        "{:?}",
        std::fs::read_link(format!("/proc/{}/exe", pty.child.as_ref().unwrap().id()))
    );
    // Split marker ('Z''Q') avoids echo match; compound {...;} prevents line-editor shells from
    // inserting newlines before clear.
    let script =
        format!("PS1=\nstty -echo\n{{ printf '\\033[2J\\033[H'; {command}; printf 'Z''Q\\n'; }}\n");
    pty.write(script.as_bytes())
        .expect("the shell takes a command");

    let mut screen = Screen::new(columns, rows);
    let mut raw = Vec::new();
    let mut omitted = 0;
    let mut terminal_result = "marker observed".to_owned();
    let mut buffer = [0_u8; 8192];
    // Only a shell that stopped answering reaches this.
    let deadline = Instant::now() + Duration::from_secs(30);
    let bound = move || deadline.checked_duration_since(Instant::now());
    loop {
        match pty.read(&mut buffer) {
            Ok(0) => {
                terminal_result = "EOF".to_owned();
                break;
            }
            Ok(count) => {
                let retained = count.min(16_384 - raw.len());
                raw.extend_from_slice(&buffer[..retained]);
                omitted += count - retained;
                screen.feed(&buffer[..count]);
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                let waited = ready(pty.fd(), Interest::Readable, &bound);
                if !matches!(waited, Ok(true)) {
                    terminal_result = format!("readiness ended: {waited:?}");
                    break;
                }
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => {
                terminal_result = format!("read failed: {error}");
                break;
            }
        }
        let finished = (0..screen.rows).any(|row| {
            screen
                .visible_line(row)
                .is_some_and(|line| line.text(0, line.columns()).contains("ZQ"))
        });
        if finished {
            break;
        }
    }
    ObservedScreen {
        screen,
        shell: format!("{shell:?} -> {:?}", std::fs::canonicalize(shell)),
        executable: format!(
            "at_spawn={executable}; at_read_completion={:?}",
            std::fs::read_link(format!("/proc/{}/exe", pty.child.as_ref().unwrap().id()))
        ),
        raw,
        omitted,
        terminal_result,
        child_result: format!("{:?}", pty.child.as_mut().unwrap().try_wait()),
    }
}

fn row(screen: &Screen, index: usize) -> String {
    screen
        .visible_line(index)
        .map(|line| line.text(0, line.columns()))
        .unwrap_or_default()
}

#[test]
fn what_a_shell_prints_is_what_the_screen_holds() {
    let screen = run("printf 'one\\ntwo\\n'", 40, 8);
    assert_eq!(row(&screen, 0), "one");
    assert_eq!(row(&screen, 1), "two");
}

#[test]
fn the_colours_a_program_asks_for_reach_the_cells() {
    let screen = run(r"printf '\033[31mred\033[0m\n'", 40, 8);
    assert_eq!(row(&screen, 0), "red");
    let line = screen.visible_line(0).expect("a row");
    assert_eq!(line.cell(0).style.foreground, Colour::Indexed(1));
    assert_eq!(line.cell(3).style.foreground, Colour::Default);
}

#[test]
fn a_program_that_draws_a_full_screen_leaves_nothing_behind_it() {
    let screen = run(
        r"printf '\033[?1049h\033[2J\033[3;5Hinside\033[?1049l'",
        40,
        8,
    );
    assert!(
        !screen.modes.alternate,
        "the program left the alternate screen switched on"
    );
    assert!(
        (0..screen.rows).all(|index| !row(&screen, index).contains("inside")),
        "what it drew there is still on the screen"
    );
}

#[test]
fn a_line_longer_than_the_window_wraps_where_the_window_ends() {
    let screen = run("printf 'abcdefghijkl\\n'", 5, 6);
    assert_eq!(row(&screen, 0), "abcde");
    assert_eq!(row(&screen, 1), "fghij");
    assert_eq!(row(&screen, 2), "kl");
    assert!(
        screen.visible_line(0).expect("a row").wrapped,
        "the first row does not know it was continued"
    );
}
