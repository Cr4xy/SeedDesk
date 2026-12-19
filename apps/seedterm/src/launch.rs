//! Reads launch arguments: the command stays a structured argv (never shell text), and the initial
//! working directory must be absolute because a relative one would resolve against the desktop's
//! arbitrary cwd.

use std::path::PathBuf;

pub fn working_directory(path: Option<PathBuf>) -> Result<Option<PathBuf>, String> {
    match path {
        Some(path) if !path.is_absolute() => {
            Err("SeedTerm's initial working directory must be absolute".to_owned())
        }
        path => Ok(path),
    }
}

/// Read SeedTerm's deliberate hold option, then leave the shared path/argv
/// grammar intact. A --hold inside the structured argv remains command data.
pub fn read(
    arguments: impl IntoIterator<Item = std::ffi::OsString>,
) -> Result<(seeddesk_app_window::shell::Launch, bool), String> {
    use seeddesk_app_window::shell::{Arguments, Launch};
    let mut hold = false;
    let mut forwarded = Vec::new();
    for argument in arguments {
        if argument == "--hold" {
            if hold {
                return Err("SeedTerm received --hold more than once.".into());
            }
            hold = true;
        } else {
            forwarded.push(argument);
        }
    }
    let launch = Arguments::new("seedterm")
        .path()
        .command()
        .read(forwarded)?;
    if hold && !matches!(&launch, Launch::Window(startup) if startup.command.is_some()) {
        return Err("SeedTerm's --hold needs a direct command to run.".into());
    }
    Ok((launch, hold))
}

pub fn start() -> (seeddesk_app_window::shell::Startup, bool) {
    use seeddesk_app_window::shell::Launch;
    match read(std::env::args_os().skip(1)) {
        Ok((Launch::Window(startup), hold)) => (startup, hold),
        Ok((Launch::BuildIdentity, _)) => {
            println!("{}", seeddesk_app_drawing::widget::build_id());
            std::process::exit(0);
        }
        Ok((Launch::Background, _)) => unreachable!("SeedTerm declares no background launch"),
        Err(refusal) => {
            eprintln!("seedterm: {refusal}");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::PathBuf;

    use seeddesk_app_window::shell::{Arguments, Launch};

    use super::working_directory;

    fn directory(given: &str) -> Result<Option<PathBuf>, String> {
        let launch = Arguments::new("seedterm")
            .path()
            .command()
            .read([OsString::from(given)])?;
        let Launch::Window(startup) = launch else {
            panic!("a directory opens a window");
        };
        working_directory(startup.path)
    }

    #[test]
    fn the_initial_directory_has_to_be_named_whole() {
        assert_eq!(
            directory("/home/person/a folder"),
            Ok(Some(PathBuf::from("/home/person/a folder")))
        );
        assert!(directory("relative/path").is_err());
        assert_eq!(
            working_directory(None),
            Ok(None),
            "a launch that names no directory opens the shell where it always does"
        );
    }
}
