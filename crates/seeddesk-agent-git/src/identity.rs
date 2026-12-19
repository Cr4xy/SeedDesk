//! The person's commit identity: the name and email their own Git
//! configuration gives, which every commit a chat keeps carries.
//!
//! Git that cannot find a configured email makes one up from the account
//! and the host name. On an ordinary desktop it then refuses to commit;
//! where the host name resolves to a full domain name it commits silently
//! under that made-up address. SeedDesk therefore never lets Git guess: it
//! reads the two settings here, hands exactly these to a chat's sandbox and
//! to its own merges, and asks Git itself whether it accepts them before a
//! chat may start. The configuration is read afresh every time, so an
//! identity the person sets later is used at once. The person can also set
//! it from the Mutator, which writes it where `git config --global` does.

use crate::command::{remove_git_environment, GIT_PATH};
use std::{
    path::Path,
    process::{Command, Stdio},
};

/// The name and email the person's Git configuration holds, each absent
/// when it is unset or blank.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PersonIdentity {
    pub name: Option<String>,
    pub email: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IdentityProblem {
    Missing { name: bool, email: bool },
    Refused { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IdentitySaveError {
    /// Git would not commit with it, so nothing was written.
    Identity(IdentityProblem),
    Write {
        reason: String,
    },
}

impl PersonIdentity {
    pub fn entered(name: &str, email: &str) -> Self {
        let value = |text: &str| {
            let text = text.trim();
            (!text.is_empty()).then(|| text.to_owned())
        };
        Self {
            name: value(name),
            email: value(email),
        }
    }

    /// The identity of the person's own Git configuration, read now with the
    /// working directory `/`, so no repository's configuration takes part.
    pub fn read() -> Self {
        Self::read_with(None, |_| {})
    }

    /// Reads the person's global identity first, falling back per field to
    /// `<common>/config`—matching what Git reads in chat sandboxes and SeedDesk merges.
    pub fn read_for_repository(common: &Path) -> Self {
        Self::read_with(Some(common), |_| {})
    }

    fn read_with(common: Option<&Path>, configure: impl Fn(&mut Command)) -> Self {
        let value = |file: Option<&Path>, key: &str| {
            let mut command = Command::new(GIT_PATH);
            remove_git_environment(&mut command);
            command.current_dir("/").arg("config");
            if let Some(file) = file {
                command.arg("--file").arg(file);
            }
            command
                .args(["--get", key])
                .stdin(Stdio::null())
                .stderr(Stdio::null());
            configure(&mut command);
            let output = command.output().ok()?;
            if !output.status.success() {
                return None;
            }
            let value = String::from_utf8(output.stdout).ok()?;
            let value = value.trim_end_matches('\n');
            (!value.trim().is_empty()).then(|| value.to_owned())
        };
        let config = common.map(|common| common.join("config"));
        let value = |key: &str| {
            value(None, key).or_else(|| config.as_deref().and_then(|file| value(Some(file), key)))
        };
        Self {
            name: value("user.name"),
            email: value("user.email"),
        }
    }

    pub fn environment(&self) -> Vec<(&'static str, &str)> {
        let mut variables = Vec::new();
        if let Some(name) = &self.name {
            variables.push(("GIT_AUTHOR_NAME", name.as_str()));
            variables.push(("GIT_COMMITTER_NAME", name.as_str()));
        }
        if let Some(email) = &self.email {
            variables.push(("GIT_AUTHOR_EMAIL", email.as_str()));
            variables.push(("GIT_COMMITTER_EMAIL", email.as_str()));
        }
        variables
    }

    pub fn check(&self) -> Result<(), IdentityProblem> {
        if self.name.is_none() || self.email.is_none() {
            return Err(IdentityProblem::Missing {
                name: self.name.is_none(),
                email: self.email.is_none(),
            });
        }
        let mut command = Command::new(GIT_PATH);
        remove_git_environment(&mut command);
        let output = command
            .current_dir("/")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .envs(self.environment())
            .args(["var", "GIT_COMMITTER_IDENT"])
            .stdin(Stdio::null())
            .output();
        match output {
            Ok(output) if output.status.success() => Ok(()),
            Ok(output) => {
                let said = String::from_utf8_lossy(&output.stderr);
                let reason = said.trim();
                let reason = reason.strip_prefix("fatal: ").unwrap_or(reason);
                Err(IdentityProblem::Refused {
                    reason: if reason.is_empty() {
                        format!("git var exited with {}", output.status)
                    } else {
                        reason.to_owned()
                    },
                })
            }
            Err(error) => Err(IdentityProblem::Refused {
                reason: format!("Git could not be started: {error}"),
            }),
        }
    }
}

impl PersonIdentity {
    /// Writes both values via `git config --global` only after `Self::check` confirms Git accepts
    /// them.
    pub fn save_globally(&self) -> Result<(), IdentitySaveError> {
        self.save_with(|_| {})
    }

    fn save_with(&self, configure: impl Fn(&mut Command)) -> Result<(), IdentitySaveError> {
        self.check().map_err(IdentitySaveError::Identity)?;
        let values = [("user.name", &self.name), ("user.email", &self.email)];
        for (key, value) in values {
            let value = value
                .as_deref()
                .expect("a checked identity has both values");
            let mut command = Command::new(GIT_PATH);
            remove_git_environment(&mut command);
            // `--` keeps a value that starts with a dash a value.
            command
                .current_dir("/")
                .args(["config", "--global", "--", key, value])
                .stdin(Stdio::null())
                .stdout(Stdio::null());
            configure(&mut command);
            let output = command.output().map_err(|error| IdentitySaveError::Write {
                reason: format!("Git could not be started: {error}"),
            })?;
            if !output.status.success() {
                let said = String::from_utf8_lossy(&output.stderr);
                let reason = said.trim();
                let reason = reason
                    .strip_prefix("error: ")
                    .or_else(|| reason.strip_prefix("fatal: "))
                    .unwrap_or(reason);
                return Err(IdentitySaveError::Write {
                    reason: if reason.is_empty() {
                        format!("git config exited with {}", output.status)
                    } else {
                        reason.to_owned()
                    },
                });
            }
        }
        Ok(())
    }
}

pub fn check_person_identity(common: &Path) -> Result<PersonIdentity, IdentityProblem> {
    let identity = PersonIdentity::read_for_repository(common);
    identity.check().map(|()| identity)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn read_in(home: &Path) -> PersonIdentity {
        read_for(home, None)
    }

    fn read_for(home: &Path, common: Option<&Path>) -> PersonIdentity {
        PersonIdentity::read_with(common, |command| {
            command
                .env("HOME", home)
                .env("XDG_CONFIG_HOME", home.join(".config"))
                .env("GIT_CONFIG_NOSYSTEM", "1");
        })
    }

    fn save_in(home: &Path, identity: &PersonIdentity) -> Result<(), IdentitySaveError> {
        identity.save_with(|command| {
            command
                .env("HOME", home)
                .env("XDG_CONFIG_HOME", home.join(".config"))
                .env("GIT_CONFIG_NOSYSTEM", "1");
        })
    }

    fn configure(home: &Path, text: &str) {
        seeddesk_atomic_file::write(home.join(".gitconfig"), text).unwrap();
    }

    #[test]
    fn a_home_without_configuration_lacks_both_and_says_so() {
        let home = tempfile::tempdir().unwrap();
        let identity = read_in(home.path());
        assert_eq!(identity, PersonIdentity::default());
        assert_eq!(
            identity.check(),
            Err(IdentityProblem::Missing {
                name: true,
                email: true
            })
        );
        assert!(identity.environment().is_empty());
    }

    #[test]
    fn each_missing_or_blank_value_is_named_on_its_own() {
        let home = tempfile::tempdir().unwrap();
        configure(home.path(), "[user]\n\tname = Ada Lovelace\n");
        assert_eq!(
            read_in(home.path()).check(),
            Err(IdentityProblem::Missing {
                name: false,
                email: true
            })
        );
        configure(
            home.path(),
            "[user]\n\tname = \"  \"\n\temail = ada@example.invalid\n",
        );
        let identity = read_in(home.path());
        assert_eq!(identity.name, None);
        assert_eq!(
            identity.check(),
            Err(IdentityProblem::Missing {
                name: true,
                email: false
            })
        );
    }

    #[test]
    fn a_complete_identity_is_read_exactly_and_accepted_by_git() {
        let home = tempfile::tempdir().unwrap();
        configure(
            home.path(),
            "[user]\n\tname = Ada \"The Countess\" Lovelace\n\temail = ada@example.invalid\n",
        );
        let identity = read_in(home.path());
        assert_eq!(identity.name.as_deref(), Some("Ada The Countess Lovelace"));
        assert_eq!(identity.email.as_deref(), Some("ada@example.invalid"));
        assert_eq!(identity.check(), Ok(()));
        assert_eq!(
            identity.environment(),
            [
                ("GIT_AUTHOR_NAME", "Ada The Countess Lovelace"),
                ("GIT_COMMITTER_NAME", "Ada The Countess Lovelace"),
                ("GIT_AUTHOR_EMAIL", "ada@example.invalid"),
                ("GIT_COMMITTER_EMAIL", "ada@example.invalid"),
            ]
        );
    }

    #[test]
    fn the_xdg_configuration_counts_like_the_home_file() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join(".config/git");
        std::fs::create_dir_all(&config).unwrap();
        seeddesk_atomic_file::write(
            config.join("config"),
            "[user]\n\tname = Ada\n\temail = ada@example.invalid\n",
        )
        .unwrap();
        assert_eq!(read_in(home.path()).check(), Ok(()));
    }

    #[test]
    fn a_repositorys_own_configuration_fills_what_the_persons_lacks() {
        let home = tempfile::tempdir().unwrap();
        let common = tempfile::tempdir().unwrap();
        seeddesk_atomic_file::write(
            common.path().join("config"),
            "[user]\n\tname = Repository Name\n\temail = repository@example.invalid\n",
        )
        .unwrap();
        configure(home.path(), "[user]\n\tname = Ada\n");
        let identity = read_for(home.path(), Some(common.path()));
        assert_eq!(identity.name.as_deref(), Some("Ada"));
        assert_eq!(
            identity.email.as_deref(),
            Some("repository@example.invalid")
        );
        assert_eq!(identity.check(), Ok(()));
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(
            read_for(home.path(), Some(empty.path())).check(),
            Err(IdentityProblem::Missing {
                name: false,
                email: true
            })
        );
    }

    #[test]
    fn a_name_git_refuses_is_reported_with_gits_reason() {
        let identity = PersonIdentity {
            name: Some("<>".to_owned()),
            email: Some("ada@example.invalid".to_owned()),
        };
        match identity.check() {
            Err(IdentityProblem::Refused { reason }) => {
                assert!(reason.contains("name"), "{reason}");
                assert!(!reason.starts_with("fatal:"), "{reason}");
            }
            other => panic!("Git accepted a name of only disallowed characters: {other:?}"),
        }
    }

    /// Verifies trimmed entry round-trip and that a value starting with a dash is still treated as
    /// a value, not a flag.
    #[test]
    fn an_entered_identity_is_saved_for_every_project_and_read_back() {
        let home = tempfile::tempdir().unwrap();
        configure(home.path(), "[user]\n\tname = Someone Else\n");
        let entered = PersonIdentity::entered("  -Ada Lovelace ", " ada@example.invalid\n");
        assert_eq!(entered.name.as_deref(), Some("-Ada Lovelace"));
        assert_eq!(save_in(home.path(), &entered), Ok(()));
        let read = read_in(home.path());
        assert_eq!(read, entered);
        assert_eq!(read.check(), Ok(()));
    }

    #[test]
    fn an_identity_git_would_not_commit_with_is_not_saved() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(
            save_in(
                home.path(),
                &PersonIdentity::entered(" ", "ada@example.invalid")
            ),
            Err(IdentitySaveError::Identity(IdentityProblem::Missing {
                name: true,
                email: false
            }))
        );
        match save_in(
            home.path(),
            &PersonIdentity::entered("<>", "ada@example.invalid"),
        ) {
            Err(IdentitySaveError::Identity(IdentityProblem::Refused { reason })) => {
                assert!(reason.contains("name"), "{reason}");
            }
            other => panic!("Git accepted a name of only disallowed characters: {other:?}"),
        }
        assert!(!home.path().join(".gitconfig").exists());
        assert_eq!(read_in(home.path()), PersonIdentity::default());
    }
}
