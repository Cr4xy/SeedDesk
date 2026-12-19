//! The background halves of the asset repositories' apps a script declares.
//!
//! A headless session starts no background half (`headless/launches.rs`), so
//! the recorder starts each one itself, from the app's footage build, beside
//! the session as the broker starts one beside a person's: in the session's
//! home, with the app-ipc channels its manifest declares, where the desktop's
//! own apps look for them. A driver's footage build stands in for the
//! hardware it follows, so Settings shows a device's real controls in a
//! recording made on a machine without it.

use crate::desktop_protocol::REPOSITORY_APP_BACKGROUND_ARGUMENT;
use anyhow::{Context, Result};
use seeddesk_test_seal::process::{OwnedProcess, ProcessSpec};
use std::collections::BTreeMap;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Where, below the home, each app-ipc channel's directory is: where the
/// broker keeps it for a person's session and Settings looks for drivers.
const CHANNELS_BELOW_HOME: &str = ".local/state/seeddesk/app-ipc";
/// What tells a program where its channels are, as the app sandbox does.
const CHANNELS_ENVIRONMENT: &str = "SEEDDESK_APP_IPC_DIR";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Half {
    pub(super) id: String,
    pub(super) program: PathBuf,
    pub(super) channels: Vec<String>,
}

impl Half {
    /// The background half of the repository app `id`, whose manifest
    /// declares `channels`, from the footage build `make footage` named.
    pub(super) fn of(
        id: &str,
        channels: &[String],
        executables: &BTreeMap<String, PathBuf>,
    ) -> Result<Self> {
        Ok(Self {
            id: id.to_owned(),
            program: executables
                .get(id)
                .with_context(|| format!("no footage build of {id} was named"))?
                .clone(),
            channels: channels.to_vec(),
        })
    }

    pub(super) fn command(&self, home: &Path) -> (Vec<String>, Vec<(&'static str, PathBuf)>) {
        let mut environment = vec![("HOME", home.to_path_buf())];
        if !self.channels.is_empty() {
            environment.push((CHANNELS_ENVIRONMENT, home.join(CHANNELS_BELOW_HOME)));
        }
        (
            vec![REPOSITORY_APP_BACKGROUND_ARGUMENT.to_owned()],
            environment,
        )
    }
}

pub(super) struct BackgroundHalves {
    processes: Vec<OwnedProcess>,
}

impl BackgroundHalves {
    pub(super) fn start(halves: &[Half], home: &Path) -> Result<Self> {
        let mut processes = Vec::new();
        for half in halves {
            for channel in &half.channels {
                let directory = home.join(CHANNELS_BELOW_HOME).join(channel);
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&directory)
                    .with_context(|| format!("make {}", directory.display()))?;
                // Private to the account, as the broker keeps it.
                std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
            }
            let (arguments, environment) = half.command(home);
            let mut spec = ProcessSpec::new(&half.program, home);
            for argument in arguments {
                spec = spec.arg(argument);
            }
            for (name, value) in environment {
                spec = spec.env(name, value);
            }
            let mut process = OwnedProcess::spawn_held(spec)
                .with_context(|| format!("start the background half of {}", half.id))?;
            process
                .release()
                .with_context(|| format!("release the background half of {}", half.id))?;
            processes.push(process);
        }
        Ok(Self { processes })
    }

    /// Ends every half, its whole tree reaped.
    pub(super) fn end(&mut self) -> Result<()> {
        for mut process in self.processes.drain(..) {
            process.cancel()?;
            process.finish()?;
        }
        Ok(())
    }
}
