use super::*;

// SeedDesk's own terminal controls always open SeedTerm; xdg-terminals.list governs desktop entries
// and xdg-terminal-exec. SeedTerm is only the empty-preference default, not a silent fallback when
// a chosen terminal is uninstalled.

pub(super) enum ChosenTerminal {
    App(Box<CatalogApplication>),
    Entry(Box<program::Application>),
}

impl ChosenTerminal {
    pub(super) fn name(&self) -> &str {
        match self {
            Self::App(application) => {
                application.display_title(locale_preferences().language.tag())
            }
            Self::Entry(application) => &application.name,
        }
    }
}

pub(super) fn no_terminal_reason(preferred: &[String]) -> String {
    match preferred.first() {
        Some(chosen) => format!(
            "The terminal you chose ({chosen}) is not installed on this machine. Choose another terminal in your xdg-terminals.list settings, then try again."
        ),
        None => "SeedTerm is not available and no other terminal has been chosen. Restore SeedTerm or choose a terminal in your xdg-terminals.list settings, then try again."
            .to_owned(),
    }
}

/// Preferred terminal identities, most preferred first. Under #[cfg(test)], uses thread-local
/// STATED_PREFERENCE instead of host config dirs so tests stay host-independent (crate::terminals
/// tests file reading).
pub(super) fn preferred_terminals() -> Vec<String> {
    #[cfg(test)]
    return STATED_PREFERENCE.with(|stated| stated.borrow().clone());
    #[cfg(not(test))]
    crate::terminals::preferred(&program::config_directories())
}

#[cfg(test)]
thread_local! {
    static STATED_PREFERENCE: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// States a terminal preference for one test, and takes it back when the
/// test returns or unwinds.
#[cfg(test)]
pub(super) struct StatedPreference;

#[cfg(test)]
impl Drop for StatedPreference {
    fn drop(&mut self) {
        STATED_PREFERENCE.with(|stated| stated.borrow_mut().clear());
    }
}

#[cfg(test)]
pub(super) fn state_terminal_preference(identities: &[&str]) -> StatedPreference {
    STATED_PREFERENCE.with(|stated| {
        *stated.borrow_mut() = identities.iter().map(|id| (*id).to_owned()).collect();
    });
    StatedPreference
}

/// Required terminal capability; catalog entries declare Directory and Command separately,
/// determining whether a repo app can satisfy a launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TerminalNeed {
    Directory,
    Command,
}

pub(super) fn chosen_terminal(preferred: &[String], need: TerminalNeed) -> Option<ChosenTerminal> {
    for identity in preferred {
        if let Some(application_id) = seeddesk_application_of(identity) {
            if let Some(application) = catalog_terminal(application_id, need) {
                return Some(ChosenTerminal::App(Box::new(application)));
            }
            continue;
        }
        if let Some(entry) = program::entry_launch(identity) {
            return Some(ChosenTerminal::Entry(Box::new(entry)));
        }
    }
    if preferred.is_empty() {
        return seedterm(need).map(|application| ChosenTerminal::App(Box::new(application)));
    }
    None
}

pub(super) fn seedterm(need: TerminalNeed) -> Option<CatalogApplication> {
    catalog_terminal(SEEDTERM_APPLICATION_ID, need)
}

fn catalog_terminal(application_id: &str, need: TerminalNeed) -> Option<CatalogApplication> {
    let applications = catalog_applications();
    app_for_program(&applications, application_id)
        .filter(|application| match need {
            TerminalNeed::Directory => application.open_path,
            TerminalNeed::Command => application.command_argv,
        })
        .cloned()
}

fn seeddesk_application_of(identity: &str) -> Option<&str> {
    identity
        .strip_prefix(SEEDDESK_ASSOCIATION_PREFIX)?
        .strip_suffix(SEEDDESK_ASSOCIATION_SUFFIX)
        .filter(|application| !application.is_empty())
}

/// Opens the terminal in directory as raw bytes so non-UTF-8 paths and shell metacharacters survive
/// intact: repo apps take the typed launch parameter, while installed terminals quote bytes
/// verbatim.
pub(super) fn open_terminal_at(
    terminal: &ChosenTerminal,
    directory: &[u8],
    rectangle_for: impl FnOnce(i32, i32) -> Option<Rect>,
    output: ShellOutput,
    source: LaunchActivationSource,
    service_request: Option<u64>,
) -> Result<DesktopAction, String> {
    match terminal {
        ChosenTerminal::App(application) => {
            let mut parameters = BTreeMap::new();
            if application.open_path {
                parameters.insert(
                    REPOSITORY_APP_OPEN_PATH_PARAMETER.to_owned(),
                    directory.to_vec(),
                );
            }
            let spec = repository_program_spec(application);
            if validate_launch_parameters(&spec, &parameters).is_err() {
                return Err(format!(
                    "This folder's path is too long for {}. Move it to a shorter path, then try again.",
                    application.title
                ));
            }
            let Some(rectangle) = rectangle_for(application.width, application.height) else {
                return Err(format!(
                    "SeedDesk could not place {} because no display is available. Reconnect a display, then try again.",
                    application.title
                ));
            };
            Ok(match service_request {
                Some(request) => launch_application_from_service(
                    &application.id,
                    rectangle,
                    LaunchSize::Desktop,
                    parameters,
                    request,
                ),
                None => {
                    launch_application(&application.id, rectangle, LaunchSize::Desktop, parameters)
                }
            })
        }
        ChosenTerminal::Entry(application) => {
            let mut command = b"cd -- ".to_vec();
            command.extend_from_slice(&shell_quoted_bytes(directory));
            command.extend_from_slice(b" && exec ");
            append_quoted_arguments(&mut command, &application.command);
            entry_terminal_launch(application, command, output, source)
        }
    }
}

/// Runs arguments as an argv vector without shell interpretation (repo apps receive typed params;
/// installed terminals quote each arg verbatim). purpose applies only to repo apps, since installed
/// terminals cannot accept one.
pub(super) fn run_in_terminal(
    terminal: &ChosenTerminal,
    arguments: &[Vec<u8>],
    directory: &[u8],
    output: ShellOutput,
    source: LaunchActivationSource,
    purpose: Option<&str>,
) -> Result<DesktopAction, String> {
    match terminal {
        ChosenTerminal::App(application) => {
            let Some(arguments) = arguments
                .iter()
                .map(|argument| String::from_utf8(argument.clone()).ok())
                .collect::<Option<Vec<_>>>()
            else {
                return Err(format!(
                    "That command cannot be passed to {}: one of its arguments is not text.",
                    application.title
                ));
            };
            let launch = launch_catalog_command_with_source(
                application,
                &arguments,
                directory,
                output,
                source,
                purpose,
            );
            if matches!(launch, DesktopAction::None) {
                return Err(format!(
                    "SeedDesk could not start {} with that command.",
                    application.title
                ));
            }
            Ok(launch)
        }
        ChosenTerminal::Entry(application) => {
            let Some(introduction) = crate::terminals::command_arguments(
                application.exec_arg.as_deref(),
                application.command.first().map_or("", String::as_str),
            ) else {
                return Err(format!(
                    "SeedDesk does not know how to hand a command to {}. Add an ExecArg line to its desktop entry, or choose another terminal in your xdg-terminals.list settings.",
                    application.name
                ));
            };
            let mut command = Vec::new();
            if !directory.is_empty() {
                command.extend_from_slice(b"cd -- ");
                command.extend_from_slice(&shell_quoted_bytes(directory));
                command.extend_from_slice(b" && ");
            }
            command.extend_from_slice(b"exec ");
            append_quoted_arguments(&mut command, &application.command);
            for argument in &introduction {
                command.push(b' ');
                command.extend_from_slice(&shell_quoted_bytes(argument.as_bytes()));
            }
            for argument in arguments {
                command.push(b' ');
                command.extend_from_slice(&shell_quoted_bytes(argument));
            }
            entry_terminal_launch(application, command, output, source)
        }
    }
}

fn append_quoted_arguments(command: &mut Vec<u8>, arguments: &[String]) {
    for (index, argument) in arguments.iter().enumerate() {
        if index > 0 {
            command.push(b' ');
        }
        command.extend_from_slice(&shell_quoted_bytes(argument.as_bytes()));
    }
}

fn entry_terminal_launch(
    application: &program::Application,
    command: Vec<u8>,
    output: ShellOutput,
    source: LaunchActivationSource,
) -> Result<DesktopAction, String> {
    if application.command.is_empty() {
        return Err(format!(
            "{} states no command line this desktop can start. Choose another terminal in your xdg-terminals.list settings.",
            application.name
        ));
    }
    let parameters = BTreeMap::from([(DESKTOP_ENTRY_COMMAND_PARAMETER.to_owned(), command)]);
    if !application_spec(DESKTOP_ENTRY_APPLICATION_ID)
        .is_some_and(|spec| validate_launch_parameters(&spec, &parameters).is_ok())
    {
        return Err(format!(
            "The command line for {} is too long to pass whole. Choose another terminal in your xdg-terminals.list settings.",
            application.name
        ));
    }
    Ok(launch_application_with_activation_source(
        DESKTOP_ENTRY_APPLICATION_ID,
        centered_in_work_area(output, OPENED_WINDOW_WIDTH, OPENED_WINDOW_HEIGHT),
        LaunchSize::Program,
        parameters,
        LaunchActivationTarget::ApplicationId {
            app_id: application.desktop_id.clone(),
        },
        source,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_repository_spelling_names_one_of_this_repositorys_apps() {
        assert_eq!(
            seeddesk_application_of("seeddesk-seedterm.desktop"),
            Some("seedterm")
        );
        assert_eq!(seeddesk_application_of("konsole.desktop"), None);
        assert_eq!(seeddesk_application_of("seeddesk-.desktop"), None);
    }

    #[test]
    fn a_missing_chosen_terminal_names_itself_rather_than_blaming_seedterm() {
        let named = no_terminal_reason(&["konsole.desktop".to_owned()]);
        assert!(named.contains("konsole.desktop"), "{named}");
        assert!(named.contains("xdg-terminals.list"), "{named}");
        let none = no_terminal_reason(&[]);
        assert!(none.contains("SeedTerm"), "{none}");
    }

    #[test]
    fn a_folder_with_shell_syntax_in_its_name_is_quoted_whole() {
        let mut command = b"cd -- ".to_vec();
        command.extend_from_slice(&shell_quoted_bytes(b"/home/person/it's $HOME"));
        command.extend_from_slice(b" && exec ");
        append_quoted_arguments(&mut command, &["/usr/bin/konsole".to_owned()]);
        assert_eq!(
            String::from_utf8(command).unwrap(),
            "cd -- '/home/person/it'\\''s $HOME' && exec '/usr/bin/konsole'"
        );
    }

    #[test]
    fn a_commands_own_arguments_never_become_shell_syntax() {
        let mut command = b"exec ".to_vec();
        append_quoted_arguments(&mut command, &["/usr/bin/alacritty".to_owned()]);
        command.push(b' ');
        command.extend_from_slice(&shell_quoted_bytes(b"-e"));
        for argument in [b"/bin/sh".to_vec(), b"-c".to_vec(), b"rm -rf /".to_vec()] {
            command.push(b' ');
            command.extend_from_slice(&shell_quoted_bytes(&argument));
        }
        assert_eq!(
            String::from_utf8(command).unwrap(),
            "exec '/usr/bin/alacritty' '-e' '/bin/sh' '-c' 'rm -rf /'"
        );
    }

    #[test]
    fn repository_terminal_identity_matches_only_its_repository() {
        let mut custom_term = super::super::tests::catalog_app("shell-term", 900, 600);
        custom_term.repository = Some("tools".to_owned());
        custom_term.open_path = true;
        custom_term.command_argv = true;
        let _catalog = super::super::tests::hold_catalog(vec![custom_term]);

        assert!(matches!(
            chosen_terminal(
                &["seeddesk-shell-term.tools.desktop".to_owned()],
                TerminalNeed::Directory,
            ),
            Some(ChosenTerminal::App(app)) if app.id == "shell-term"
        ));
        assert!(matches!(
            chosen_terminal(
                &["seeddesk-shell-term.desktop".to_owned()],
                TerminalNeed::Command,
            ),
            Some(ChosenTerminal::App(app)) if app.id == "shell-term"
        ));
        assert!(chosen_terminal(
            &["seeddesk-shell-term.other.desktop".to_owned()],
            TerminalNeed::Directory,
        )
        .is_none());
    }
}
