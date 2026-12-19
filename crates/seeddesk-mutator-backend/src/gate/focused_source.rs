//! Diagnostic source observations. These are never proofs or build receipts.

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::Read,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::Path,
};

pub(super) const REQUEST_ENV: &str = "SEEDDESK_FOCUSED_SOURCE_REQUEST";
const MARKER: &[u8] = b"SEEDDESK_FOCUSED_SOURCE ";
const MAX_PHASES: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Checkout {
    head: String,
    fingerprint: String,
    dirty: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Repository {
    name: String,
    #[serde(flatten)]
    source: Checkout,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Source {
    #[serde(flatten)]
    checkout: Checkout,
    repositories: Vec<Repository>,
}

/// How a source is read: a chat's worktree through the helper for a chat's
/// tree, or an app repository's clone, which no agent can write, directly.
enum Reader<'a> {
    Chat(&'a crate::ChatGit),
    Clone,
}

impl Reader<'_> {
    fn head(&self, root: &Path) -> Result<Vec<u8>> {
        match self {
            Reader::Chat(git) => Ok(git.head()?.into_bytes()),
            Reader::Clone => git(root, &["rev-parse", "HEAD"]),
        }
    }

    fn listing(&self, root: &Path) -> Result<Vec<u8>> {
        let arguments = ["-z", "--cached", "--others", "--exclude-standard"];
        match self {
            Reader::Chat(git) => Ok(git
                .stdout(
                    git.tree().ls_files(&arguments),
                    "list a diagnostic's source",
                )?
                .into_bytes()),
            Reader::Clone => {
                let mut full = vec!["ls-files"];
                full.extend(arguments);
                git(root, &full)
            }
        }
    }

    fn status(&self, root: &Path) -> Result<Vec<u8>> {
        let arguments = ["--porcelain", "--untracked-files=all"];
        match self {
            Reader::Chat(git) => Ok(git
                .stdout(
                    git.tree().status(&arguments),
                    "read a diagnostic's source status",
                )?
                .into_bytes()),
            Reader::Clone => {
                let mut full = vec!["status"];
                full.extend(arguments);
                git(root, &full)
            }
        }
    }
}

fn git(root: &Path, arguments: &[&str]) -> Result<Vec<u8>> {
    let output = seeddesk_agent_git::own_repository_git(root)?
        .arg("--no-optional-locks")
        .args(arguments)
        .output()?;
    ensure!(output.status.success(), "cannot read diagnostic source");
    Ok(output.stdout)
}

fn paths(reader: &Reader<'_>, root: &Path) -> Result<BTreeSet<Vec<u8>>> {
    Ok(reader
        .listing(root)?
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(<[u8]>::to_vec)
        .collect())
}

fn stamp(info: &fs::Metadata) -> (u64, u64, u32, u64, i64, i64, i64, i64) {
    (
        info.dev(),
        info.ino(),
        info.mode(),
        info.len(),
        info.mtime(),
        info.mtime_nsec(),
        info.ctime(),
        info.ctime_nsec(),
    )
}

fn checkout(reader: &Reader<'_>, root: &Path) -> Result<Checkout> {
    let head = String::from_utf8(reader.head(root)?)?.trim().to_owned();
    let listing = paths(reader, root)?;
    let mut digest = Sha256::new();
    digest.update(b"seeddesk-focused-source-v1\0");
    for name in &listing {
        let path = root.join(std::ffi::OsStr::from_bytes(name));
        let before = match fs::symlink_metadata(&path) {
            Ok(info) => info,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        let (mode, content) = if before.file_type().is_symlink() {
            (
                "120000",
                Sha256::digest(fs::read_link(&path)?.as_os_str().as_bytes()),
            )
        } else {
            ensure!(before.is_file(), "unsupported diagnostic source entry");
            let mut file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open(&path)?;
            ensure!(
                stamp(&before) == stamp(&file.metadata()?),
                "source changed during collection"
            );
            let mut file_digest = Sha256::new();
            let mut buffer = [0; 64 * 1024];
            loop {
                let count = file.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                file_digest.update(&buffer[..count]);
            }
            ensure!(
                stamp(&before) == stamp(&file.metadata()?),
                "source changed during collection"
            );
            (
                if before.mode() & 0o111 == 0 {
                    "100644"
                } else {
                    "100755"
                },
                file_digest.finalize(),
            )
        };
        ensure!(
            stamp(&before) == stamp(&fs::symlink_metadata(path)?),
            "source changed during collection"
        );
        digest.update(name);
        digest.update(b"\0");
        digest.update(mode.as_bytes());
        digest.update(b"\0");
        digest.update(content);
    }
    ensure!(
        listing == paths(reader, root)? && head.as_bytes() == reader.head(root)?.trim_ascii(),
        "source changed during collection"
    );
    Ok(Checkout {
        head,
        fingerprint: seeddesk_core::digest::hex(digest.finalize()),
        dirty: !reader.status(root)?.is_empty(),
    })
}

pub(super) fn request(workspace: &crate::ChatWorkspace) -> Option<Source> {
    let read = || -> Result<Source> {
        let mut repositories = workspace
            .asset_repository_host_input()?
            .map(|input| input.repositories)
            .unwrap_or_default();
        repositories.sort_by(|left, right| left.name.cmp(&right.name));
        let own = workspace.chat_git()?;
        Ok(Source {
            checkout: checkout(&Reader::Chat(&own), &workspace.path)?,
            repositories: repositories
                .into_iter()
                .map(|repository| {
                    // An opened app worktree is the chat's; any other
                    // checkout named is the repository's clone.
                    let opened = workspace
                        .app_worktrees
                        .iter()
                        .find(|app| app.path == repository.checkout)
                        .map(|app| app.reading_git())
                        .transpose()?;
                    let reader = match &opened {
                        Some(git) => Reader::Chat(git),
                        None => Reader::Clone,
                    };
                    Ok(Repository {
                        name: repository.name.to_string(),
                        source: checkout(&reader, &repository.checkout)?,
                    })
                })
                .collect::<Result<_>>()?,
        })
    };
    read().ok()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Receipt {
    schema: u32,
    event: String,
    phase: String,
    command: String,
    source: Option<Source>,
    #[serde(default)]
    at: u64,
}

impl Source {
    fn compact(&self) -> serde_json::Value {
        serde_json::json!({
            "head": self.checkout.head, "fingerprint": self.checkout.fingerprint,
            "dirty": self.checkout.dirty, "repository_count": self.repositories.len(),
            "repositories_fingerprint": seeddesk_core::digest::hex(Sha256::digest(serde_json::to_vec(&self.repositories).unwrap_or_default())),
        })
    }

    fn valid(&self) -> bool {
        let valid_checkout = |source: &Checkout| {
            source.head.len() == 40
                && source.head.bytes().all(|byte| byte.is_ascii_hexdigit())
                && source.fingerprint.len() == 64
                && source
                    .fingerprint
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit())
        };
        valid_checkout(&self.checkout)
            && self.repositories.len() <= 32
            && self.repositories.iter().all(|repository| {
                repository.name.len() <= 128 && valid_checkout(&repository.source)
            })
    }
}

/// Keep attribution outside the output tail, so verbose tests cannot erase it.
#[derive(Debug, Default)]
pub(super) struct Receipts {
    request: Option<Source>,
    requested: bool,
    phases: Vec<Receipt>,
    first: Option<Source>,
    last: Option<Receipt>,
    source_changed: bool,
    mixed_source: bool,
    unavailable: bool,
    truncated: bool,
}

impl Receipts {
    pub(super) fn retain(&mut self, line: &[u8]) {
        if line == b"SEEDDESK_FOCUSED_SOURCE_UNAVAILABLE" {
            self.unavailable = true;
            return;
        }
        let Some(record) = line.strip_prefix(MARKER) else {
            return;
        };
        let Ok(receipt) = serde_json::from_slice::<Receipt>(record) else {
            self.unavailable = true;
            return;
        };
        if receipt.schema != 1
            || !matches!(receipt.event.as_str(), "request" | "start" | "end")
            || !receipt.source.as_ref().is_none_or(Source::valid)
            || (receipt.event != "request" && !crate::is_chat_identity(&receipt.phase))
            || !matches!(
                receipt.command.as_str(),
                "request" | "build" | "check" | "clippy" | "test" | "bench"
            )
        {
            self.unavailable = true;
            return;
        }
        if receipt.event == "request" {
            if !self.requested {
                self.requested = true;
                self.request = receipt.source;
                self.unavailable |= self.request.is_none();
            }
            return;
        }
        self.unavailable |= receipt.source.is_none();
        if self.last.as_ref().is_none_or(|last| last.at <= receipt.at) {
            self.last = Some(receipt.clone());
        }
        if let Some(source) = &receipt.source {
            self.source_changed |= self
                .request
                .as_ref()
                .is_some_and(|request| request != source);
            self.mixed_source |= self.first.as_ref().is_some_and(|first| first != source);
            self.first.get_or_insert_with(|| source.clone());
        }
        if self
            .phases
            .iter()
            .any(|old| old.phase == receipt.phase && old.event == receipt.event)
        {
            return;
        }
        if self.phases.len() < MAX_PHASES * 2 {
            self.phases.push(receipt);
            self.phases.sort_by_key(|receipt| receipt.at);
        } else {
            self.truncated = true;
        }
    }

    pub(super) fn report(&self) -> serde_json::Value {
        serde_json::json!({
            "request": self.request.as_ref().map(Source::compact),
            "phases": self.phases.iter().map(|receipt| serde_json::json!({
                "event": receipt.event, "phase": receipt.phase, "command": receipt.command,
                "at": receipt.at,
                "source": receipt.source.as_ref().map(Source::compact),
            })).collect::<Vec<_>>(),
            "source_changed": self.source_changed,
            "mixed_source": self.mixed_source,
            "unavailable": self.unavailable || !self.requested || self.phases.is_empty(),
            "truncated": self.truncated,
            "last_observed": self.last.as_ref().map(|receipt| serde_json::json!({
                "phase": receipt.phase, "event": receipt.event, "at": receipt.at,
                "source": receipt.source.as_ref().map(Source::compact),
            })),
            "incomplete": self.phases.iter().any(|receipt| !self.phases.iter().any(|other| other.phase == receipt.phase && other.event != receipt.event)),
        })
    }

    pub(super) fn inspection_report(&self) -> serde_json::Value {
        Self::compact_report(self.report())
    }

    pub(super) fn compact_report(mut report: serde_json::Value) -> serde_json::Value {
        if let Some(phases) = report["phases"].as_array_mut() {
            let total = phases.len();
            if total > 4 {
                phases.drain(2..total - 2);
            }
            report["omitted_receipts"] = serde_json::json!(total.saturating_sub(4));
        }
        report
    }

    pub(super) fn summary(&self) -> String {
        if !self.requested && self.phases.is_empty() {
            return String::new();
        }
        let latest = self
            .last
            .as_ref()
            .and_then(|receipt| receipt.source.as_ref())
            .map(|source| {
                format!(
                    " Last observed HEAD {}, fingerprint {}.",
                    source.checkout.head, source.checkout.fingerprint
                )
            })
            .unwrap_or_default();
        let incomplete = self.report()["incomplete"].as_bool().unwrap_or(true);
        format!("Focused source attribution: source_changed={}, mixed_source={}, unavailable={}, incomplete={incomplete}, truncated={}.{latest} Read SEEDDESK_FOCUSED_SOURCE records in the retained output for each Cargo phase.\n",
            self.source_changed, self.mixed_source, self.unavailable || !self.requested || self.phases.is_empty(), self.truncated)
    }
}

pub(super) fn request_line(source: &Option<Source>) -> String {
    format!(
        "SEEDDESK_FOCUSED_SOURCE {}\n",
        serde_json::json!({
            "schema": 1, "event": "request", "phase": "", "command": "request", "source": source,
        })
    )
}

#[cfg(test)]
#[path = "focused_source_tests.rs"]
mod tests;
