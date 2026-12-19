//! Which terminal this session opens, and how a command is handed to it.
//!
//! A terminal is not a MIME type. Nothing a file or a link is says which
//! terminal a person wants, so the choice is kept where the
//! `xdg-terminal-exec` project keeps it — a short list of desktop-entry
//! identities in `xdg-terminals.list`, most preferred first, with a
//! desktop-specific file taking precedence over the shared one. A program that
//! already speaks that convention finds the same choice this desktop reads,
//! and a person who changes it in another tool changes it here too.
//!
//! The second half is the part that cannot be guessed. `terminal -e command`
//! is a habit rather than a contract: `xfce4-terminal` wants `-x` for an
//! argument vector, `gnome-terminal`, `ptyxis`, `kitty` and `foot` want `--`,
//! and `wezterm` wants two words. Some terminals take no argument vector at
//! all: they join the words and run them through a shell, which would read a
//! program's own arguments as shell syntax, so this desktop hands them no
//! command. An entry may
//! state its own answer with `ExecArg`, which is what the terminal-execution
//! project added the key for; where it does not, the table below answers for
//! the terminals people actually have installed, and a terminal in neither is
//! reported as one this desktop cannot hand a command to rather than being
//! started on a guess.

use std::path::{Path, PathBuf};

/// The shared preference file, which every desktop reading this convention
/// consults.
pub const PREFERENCE_FILE: &str = "xdg-terminals.list";
/// SeedDesk's own name, as `XDG_CURRENT_DESKTOP` states it, lowercased for
/// the desktop-specific file name.
pub const DESKTOP_NAME: &str = "seeddesk";
/// How many identities one preference file contributes. A real one holds one
/// or two; the bound keeps a file somebody filled from a script out of a
/// request's time.
pub const MAX_PREFERRED_TERMINALS: usize = 32;
const MAX_PREFERENCE_FILE_BYTES: u64 = 64 * 1024;

#[must_use]
pub fn desktop_preference_file() -> String {
    format!("{DESKTOP_NAME}-{PREFERENCE_FILE}")
}

/// Every preference file, most authoritative first, for the configuration
/// directories this session reads in order.
#[must_use]
pub fn preference_paths(config_directories: &[PathBuf]) -> Vec<PathBuf> {
    let specific = desktop_preference_file();
    config_directories
        .iter()
        .flat_map(|directory| [directory.join(&specific), directory.join(PREFERENCE_FILE)])
        .collect()
}

/// Validates a terminal desktop-entry ID using the association table's alphabet rather than
/// requiring an on-disk .desktop file, so repository apps without their own desktop entry (like
/// SeedTerm) remain selectable.
#[must_use]
pub fn valid_terminal_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 255
        && value.ends_with(".desktop")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

/// Parses identities in order, skipping blank lines, # comments, and invalid entries so one
/// malformed line does not stop the rest of the user's preferences from being read.
#[must_use]
pub fn identities_in(contents: &str) -> Vec<String> {
    let mut identities = Vec::new();
    for line in contents.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || !valid_terminal_id(line) {
            continue;
        }
        if !identities.iter().any(|held| held == line) {
            identities.push(line.to_owned());
        }
        if identities.len() >= MAX_PREFERRED_TERMINALS {
            break;
        }
    }
    identities
}

/// This session's preferred terminals, most preferred first, gathered across
/// every preference file in order.
#[must_use]
pub fn preferred(config_directories: &[PathBuf]) -> Vec<String> {
    let mut preferred: Vec<String> = Vec::new();
    for path in preference_paths(config_directories) {
        let Some(contents) = read_preference_file(&path) else {
            continue;
        };
        for identity in identities_in(&contents) {
            if !preferred.contains(&identity) {
                preferred.push(identity);
            }
            if preferred.len() >= MAX_PREFERRED_TERMINALS {
                return preferred;
            }
        }
    }
    preferred
}

fn read_preference_file(path: &Path) -> Option<String> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_PREFERENCE_FILE_BYTES {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// Omit terminals that join args or invoke a shell; only list ones passing argv verbatim.
const EXEC_ARGUMENTS: &[(&str, &[&str])] = &[
    // alacritty/src/cli.rs, `TerminalOptions::command`.
    ("alacritty", &["-e"]),
    // foot: main.c, `main`, then slave.c, `slave_exec`.
    ("foot", &["--"]),
    // foot: client.c, `main`, each word sent as its own string.
    ("footclient", &["--"]),
    // gnome-terminal: src/terminal-options.cc, `terminal_options_parse`.
    ("gnome-terminal", &["--"]),
    // GNOME Console: src/kgx-utils.c, `kgx_filter_arguments`.
    ("kgx", &["--"]),
    // kitty/launcher/cli-parser.h, `parse_cli_loop`, then kitty/child.c.
    ("kitty", &["--"]),
    // mate-terminal: src/terminal-options.c, `terminal_options_parse`.
    ("mate-terminal", &["-x"]),
    // ptyxis: src/ptyxis-early-options.c, `_ptyxis_early_options_parse`.
    ("ptyxis", &["--"]),
    // rio: frontends/rioterm/src/cli.rs, `TerminalOptions::command`.
    ("rio", &["-e"]),
    // rxvt 2.7: src/init.c, `rxvt_init_resources`, then `rxvt_run_child`.
    ("rxvt", &["-e"]),
    // rxvt-unicode: src/xdefaults.C, `rxvt_term::get_options`, then
    // src/init.C, `rxvt_term::run_child`.
    ("rxvt-unicode", &["-e"]),
    // st: x.c, `main`, then st.c, `execsh`.
    ("st", &["-e"]),
    // -u keeps args in this process as argv; forwarding to an existing Terminator joins them for
    // its shell.
    ("terminator", &["-u", "-x"]),
    // rxvt-unicode, as above.
    ("urxvt", &["-e"]),
    // wezterm-gui-subcommands/src/lib.rs, `StartCommand::prog`, then
    // pty/src/cmdbuilder.rs, `CommandBuilder::as_command`.
    ("wezterm", &["start", "--"]),
    // xfce4-terminal: terminal/terminal-options.c,
    // `terminal_window_attr_parse`.
    ("xfce4-terminal", &["-x"]),
];

/// Returns command-introducer flags for a terminal, or None if unknown rather than guessing.
/// Entry-declared ExecArg overrides the built-in table and is split as a desktop-entry string list
/// (e.g. "start;--;" -> ["start", "--"]).
#[must_use]
pub fn command_arguments(declared: Option<&str>, program: &str) -> Option<Vec<String>> {
    if let Some(declared) = declared {
        return Some(
            declared
                .split(';')
                .map(str::trim)
                .filter(|argument| !argument.is_empty())
                .map(str::to_owned)
                .collect(),
        );
    }
    let name = Path::new(program)
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())?;
    EXEC_ARGUMENTS
        .iter()
        .find(|(known, _)| *known == name)
        .map(|(_, arguments)| {
            arguments
                .iter()
                .map(|argument| (*argument).to_owned())
                .collect()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_desktop_specific_file_is_read_before_the_shared_one() {
        let directories = [
            PathBuf::from("/home/person/.config"),
            PathBuf::from("/etc/xdg"),
        ];
        assert_eq!(
            preference_paths(&directories),
            [
                PathBuf::from("/home/person/.config/seeddesk-xdg-terminals.list"),
                PathBuf::from("/home/person/.config/xdg-terminals.list"),
                PathBuf::from("/etc/xdg/seeddesk-xdg-terminals.list"),
                PathBuf::from("/etc/xdg/xdg-terminals.list"),
            ]
        );
    }

    #[test]
    fn a_preference_file_names_entries_in_order_and_drops_what_is_not_one() {
        let contents = "# my terminals\n\nkonsole.desktop\n../etc/passwd\n\
                        seeddesk-seedterm.desktop\nkonsole.desktop\nnot-an-entry\n";
        assert_eq!(
            identities_in(contents),
            ["konsole.desktop", "seeddesk-seedterm.desktop"]
        );
    }

    #[test]
    fn a_preference_file_is_bounded() {
        let contents = (0..MAX_PREFERRED_TERMINALS + 10)
            .map(|index| format!("terminal{index}.desktop\n"))
            .collect::<String>();
        assert_eq!(identities_in(&contents).len(), MAX_PREFERRED_TERMINALS);
    }

    /// The whole reading, over real files in the order the convention states:
    /// the desktop-specific file first, then the shared one, then the
    /// machine's own, with what a later file names kept behind as a fallback.
    #[test]
    fn the_preference_is_read_across_the_files_in_order() {
        let config = tempfile::tempdir().unwrap();
        let system = tempfile::tempdir().unwrap();
        let directories = [config.path().to_path_buf(), system.path().to_path_buf()];
        assert!(preferred(&directories).is_empty(), "nothing chosen yet");

        seeddesk_atomic_file::write(system.path().join(PREFERENCE_FILE), "vendor.desktop\n")
            .unwrap();
        assert_eq!(preferred(&directories), ["vendor.desktop"]);

        seeddesk_atomic_file::write(config.path().join(PREFERENCE_FILE), "konsole.desktop\n")
            .unwrap();
        assert_eq!(
            preferred(&directories),
            ["konsole.desktop", "vendor.desktop"]
        );

        seeddesk_atomic_file::write(
            config.path().join(desktop_preference_file()),
            "# only here\nseeddesk-seedterm.desktop\n",
        )
        .unwrap();
        assert_eq!(
            preferred(&directories),
            [
                "seeddesk-seedterm.desktop",
                "konsole.desktop",
                "vendor.desktop"
            ],
            "a desktop-specific choice stands in front of, not instead of, the rest"
        );

        // A file that is not a file, or is far larger than a preference has
        // any business being, states nothing rather than stalling a request.
        seeddesk_atomic_file::write(
            config.path().join(desktop_preference_file()),
            "x.desktop\n".repeat(usize::try_from(MAX_PREFERENCE_FILE_BYTES).unwrap()),
        )
        .unwrap();
        assert_eq!(preferred(&directories)[0], "konsole.desktop");
    }

    #[test]
    fn only_an_entry_identity_may_be_preferred() {
        assert!(valid_terminal_id("org.kde.konsole.desktop"));
        assert!(valid_terminal_id("seeddesk-seedterm.desktop"));
        assert!(!valid_terminal_id("konsole"));
        assert!(!valid_terminal_id("../konsole.desktop"));
        assert!(!valid_terminal_id("my terminal.desktop"));
    }

    /// `-e` is a habit, not a contract. A terminal in neither the entry's own
    /// statement nor the table is one this desktop refuses to guess at.
    #[test]
    fn a_command_argument_comes_from_the_entry_then_the_table_and_never_a_guess() {
        assert_eq!(
            command_arguments(Some("start;--;"), "/usr/bin/wezterm"),
            Some(vec!["start".to_owned(), "--".to_owned()])
        );
        assert_eq!(
            command_arguments(None, "/usr/bin/xfce4-terminal"),
            Some(vec!["-x".to_owned()])
        );
        assert_eq!(
            command_arguments(None, "/usr/bin/gnome-terminal"),
            Some(vec!["--".to_owned()])
        );
        assert_eq!(
            command_arguments(None, "kitty"),
            Some(vec!["--".to_owned()])
        );
        assert_eq!(
            command_arguments(None, "/usr/bin/terminator"),
            Some(vec!["-u".to_owned(), "-x".to_owned()])
        );
        assert_eq!(command_arguments(None, "/opt/vendor/newterm"), None);
        // An entry that states an empty list has said "nothing in front".
        assert_eq!(command_arguments(Some(""), "newterm"), Some(Vec::new()));
    }

    /// Terminology joins the words after `-e` and runs them with `$SHELL -c`,
    /// so it is handed no command; it still opens as a plain terminal.
    #[test]
    fn terminology_is_handed_no_command() {
        assert_eq!(command_arguments(None, "terminology"), None);
        assert_eq!(command_arguments(None, "/usr/bin/terminology"), None);
    }

    /// Every terminal whose source runs the words through a shell, or splits
    /// them again, is out of the table, as is one that does so only when the
    /// program cannot be started.
    #[test]
    fn terminals_that_reread_a_command_are_handed_none() {
        for program in [
            "blackbox",
            "blackbox-terminal",
            "contour",
            "cool-retro-term",
            "deepin-terminal",
            "ghostty",
            "konsole",
            "lxterminal",
            "mlterm",
            "qterminal",
            "roxterm",
            "terminology",
            "termite",
            "tilix",
            "uxterm",
            "xterm",
        ] {
            assert_eq!(command_arguments(None, program), None, "{program}");
        }
    }

    #[test]
    fn the_table_is_sorted_and_holds_one_answer_per_program() {
        let mut names = EXEC_ARGUMENTS
            .iter()
            .map(|(name, _)| *name)
            .collect::<Vec<_>>();
        let listed = names.clone();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names, listed, "keep the table sorted and free of repeats");
    }
}
