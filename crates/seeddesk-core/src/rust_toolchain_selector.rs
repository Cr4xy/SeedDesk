//! The trusted Rust toolchain selector: the system package's rustup, never an
//! executable from the account. The Merge Manager runs it, and the controller's
//! preflight accepts it in place of rustup's command proxies, which Fedora's
//! package does not install.

use crate::system_executables::{first_verified_path, resolve_system_executable_candidates};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use std::{
    ffi::OsStr,
    fs, io,
    os::unix::process::CommandExt,
    path::{Component, Path, PathBuf},
    process::Command,
};

/// Fedora installs only /usr/bin/rustup-init, which acts as rustup only when argv[0] is "rustup"
/// (otherwise it installs account-writable rustup).
pub const RUSTUP_SELECTOR: &str = include_str!("../../../config/rustup-selector.json");
/// The only name a selector may run under.
const SELECTOR_NAME: &str = "rustup";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SelectorList {
    schema: u32,
    candidates: Vec<SelectorCandidate>,
}

/// One known location, and the name it must run under when that is not its own.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SelectorCandidate {
    pub path: String,
    #[serde(default)]
    pub argv0: Option<String>,
}

/// The verified rustup: its own path, never a link's target, runs as `argv0`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RustupSelector {
    pub path: PathBuf,
    pub argv0: String,
}

impl RustupSelector {
    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.path);
        command.arg0(&self.argv0);
        command
    }
}

/// The candidates a selector list names, each a clean absolute path that runs
/// as `rustup`: under its own name only when that is its name.
pub fn selector_candidates(text: &str) -> Result<Vec<SelectorCandidate>> {
    let list: SelectorList =
        serde_json::from_str(text).context("the Rust toolchain selector list is not valid")?;
    ensure!(
        list.schema == 1 && !list.candidates.is_empty(),
        "the Rust toolchain selector list must hold schema 1 and its candidates"
    );
    for candidate in &list.candidates {
        let path = Path::new(&candidate.path);
        ensure!(
            path.is_absolute()
                && path
                    .components()
                    .all(|part| matches!(part, Component::RootDir | Component::Normal(_))),
            "Rust toolchain selector candidate {} is not a clean absolute path",
            candidate.path
        );
        let name = candidate
            .argv0
            .as_deref()
            .or_else(|| path.file_name().and_then(OsStr::to_str));
        ensure!(
            name == Some(SELECTOR_NAME),
            "Rust toolchain selector candidate {} would not run as {SELECTOR_NAME}",
            candidate.path
        );
    }
    Ok(list.candidates)
}

/// The first present candidate `verify` accepts. Only absence moves on: an
/// unsafe preferred location refuses rather than give way to a later one.
pub fn select_rustup(
    candidates: &[SelectorCandidate],
    mut verify: impl FnMut(&Path) -> Result<()>,
) -> Result<RustupSelector> {
    let paths = candidates
        .iter()
        .map(|candidate| candidate.path.as_str())
        .collect::<Vec<_>>();
    let chosen = first_verified_path(&paths, |path| match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        _ => verify(path).map(|()| Some(path.to_path_buf())),
    })?;
    let candidate = candidates
        .iter()
        .find(|candidate| Path::new(&candidate.path) == chosen)
        .context("the selected Rust toolchain selector is not a candidate")?;
    Ok(RustupSelector {
        argv0: candidate
            .argv0
            .clone()
            .unwrap_or_else(|| candidate.path.clone()),
        path: chosen,
    })
}

/// Trust the system package, never an executable from the account: every
/// link, directory and the program itself must be immutable root's.
pub fn protected_rustup() -> Result<RustupSelector> {
    select_rustup(&selector_candidates(RUSTUP_SELECTOR)?, |path| {
        let path = path.to_str().context("selector paths are UTF-8")?;
        resolve_system_executable_candidates(&[path], "Rust toolchain selector").map(drop)
    })
    .context("the system Rust installer is not protected from account writes")
}
