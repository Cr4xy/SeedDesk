//! The other machines this window can watch, and where their names come from.
//!
//! A machine is the SSH alias, or `user@host`, the person typed under **Add
//! machine...**. The list is the person's choice and is kept in this app's own
//! configuration, one document for every window. Nothing else about a machine
//! is kept: its readings live only as long as a window shows it.
//!
//! **Add machine...** suggests names the person has already given this
//! computer elsewhere: the `Host` entries of their own `~/.ssh/config`, and
//! the servers they added to the Mutator's **Servers** page. Both are only
//! read, never changed, and a suggestion becomes a machine only when the person
//! picks it.

use std::path::{Path, PathBuf};

use seeddesk_app_storage::homes::Home;
use seeddesk_app_storage::saved::{self, Format, Saved};
use serde::{Deserialize, Serialize};

use crate::remote::valid_alias;

/// The most machines one list holds. A picker longer than this is no longer
/// something a person chooses from.
pub const MAX_MACHINES: usize = 32;

pub const MAX_SUGGESTIONS: usize = 8;

const MAX_SUGGESTION_SOURCE_BYTES: u64 = 256 * 1024;

const DIRECTORY: &str = "seeddesk-task-manager";
const FILE: &str = "machines.json";

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Document {
    pub machines: Vec<String>,
}

impl Saved for Document {
    const FORMAT: Format = Format::versioned("schema", 1, 64 * 1024).owner_only();

    fn settled(mut self) -> Result<Self, String> {
        let mut kept = Vec::new();
        for machine in self.machines {
            if valid_alias(&machine) && !kept.contains(&machine) && kept.len() < MAX_MACHINES {
                kept.push(machine);
            }
        }
        self.machines = kept;
        Ok(self)
    }
}

fn directory() -> Option<PathBuf> {
    Home::Config.app_directory(DIRECTORY)
}

/// The machines the person added, in the order they added them. A list
/// that cannot be read is no machines rather than a refusal to open.
#[must_use]
pub fn load() -> Vec<String> {
    directory().map_or_else(Vec::new, |directory| load_from(&directory))
}

fn load_from(directory: &Path) -> Vec<String> {
    saved::Document::<Document>::in_directory(directory, FILE)
        .load()
        .ok()
        .flatten()
        .map(|document| document.machines)
        .unwrap_or_default()
}

pub fn save(machines: &[String]) -> Result<(), String> {
    let directory = directory().ok_or_else(|| {
        crate::locale::text("This session has no home folder to keep the machine list in.")
            .to_owned()
    })?;
    save_to(&directory, machines)
}

fn save_to(directory: &Path, machines: &[String]) -> Result<(), String> {
    std::fs::create_dir_all(directory)
        .map_err(|_| crate::locale::text("The machine list could not be saved.").to_owned())?;
    saved::Document::<Document>::in_directory(directory, FILE)
        .save(&Document {
            machines: machines.to_vec(),
        })
        .map_err(|_| crate::locale::text("The machine list could not be saved.").to_owned())
}

#[must_use]
pub fn suggestions(known: &[String]) -> Vec<String> {
    let ssh_config = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .and_then(|home| read_bounded(&home.join(".ssh/config")));
    let servers = Home::Config
        .of_session()
        .and_then(|config| read_bounded(&config.join("seeddesk/gate-runner-servers.json")));
    suggested(ssh_config.as_deref(), servers.as_deref(), known)
}

fn read_bounded(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_SUGGESTION_SOURCE_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

fn suggested(ssh_config: Option<&str>, servers: Option<&str>, known: &[String]) -> Vec<String> {
    let mut names = Vec::new();
    if let Some(servers) =
        servers.and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
    {
        for server in servers
            .get("servers")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(alias) = server.get("alias").and_then(serde_json::Value::as_str) {
                names.push(alias.to_owned());
            }
        }
    }
    for line in ssh_config.unwrap_or_default().lines() {
        let line = line.trim();
        let Some((keyword, rest)) =
            line.split_once(|character: char| character.is_whitespace() || character == '=')
        else {
            continue;
        };
        if !keyword.eq_ignore_ascii_case("host") {
            continue;
        }
        // A pattern names many machines or none; only a plain name is one.
        names.extend(
            rest.trim_start_matches(|character: char| {
                character.is_whitespace() || character == '='
            })
            .split_whitespace()
            .filter(|name| !name.contains(['*', '?', '!']))
            .map(str::to_owned),
        );
    }
    let mut kept: Vec<String> = Vec::new();
    for name in names {
        if valid_alias(&name) && !known.contains(&name) && !kept.contains(&name) {
            kept.push(name);
        }
        if kept.len() == MAX_SUGGESTIONS {
            break;
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_app_storage::test_support::Directory;

    #[test]
    fn the_list_is_kept_and_a_hand_edited_one_is_put_right() {
        let scratch = Directory::new("task-manager-machines");
        let directory = scratch.path.as_path();
        assert!(load_from(directory).is_empty());
        save_to(directory, &["builder".to_owned(), "nas".to_owned()]).expect("saved");
        assert_eq!(load_from(directory), ["builder", "nas"]);

        seeddesk_atomic_file::write(
            directory.join(FILE),
            r#"{"schema":1,"machines":["nas","nas","-oEvil","two words","pi"]}"#,
        )
        .expect("edited by hand");
        assert_eq!(load_from(directory), ["nas", "pi"]);

        seeddesk_atomic_file::write(directory.join(FILE), "not json").expect("damaged");
        assert!(load_from(directory).is_empty());
    }

    #[test]
    fn suggestions_are_plain_names_this_computer_already_knows() {
        let config = "\
            # my machines\n\
            Host builder nas\n\
            \x20 HostName 10.0.0.2\n\
            host=pi\n\
            Host *.example !secret web?\n\
            Match host other\n";
        let servers = r#"{"schema":1,"servers":[{"alias":"gpu-box","directory":null}]}"#;
        assert_eq!(
            suggested(Some(config), Some(servers), &["nas".to_owned()]),
            ["gpu-box", "builder", "pi"]
        );
        assert!(suggested(None, Some("not json"), &[]).is_empty());
        let many = (0..20).map(|n| format!("Host m{n}\n")).collect::<String>();
        assert_eq!(suggested(Some(&many), None, &[]).len(), MAX_SUGGESTIONS);
    }
}
