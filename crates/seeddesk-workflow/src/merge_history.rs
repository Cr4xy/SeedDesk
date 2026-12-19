//! Permanent observations of SeedDesk-owned merges, never merge authority.
//!
//! Each attempt is an atomically replaced document. Independent writers use
//! different UUIDs, so no shared lock or rotating activity log is involved.
//! Input pairs identify incidents across retries and reversed chat handoffs;
//! the report, not the writer, deduplicates them. Paths are repository-relative
//! Git names, intentionally recorded here rather than in content-free telemetry.

use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::chat_range::GitReads;

pub const DIRECTORY_NAME: &str = "merge-history";
pub const SCHEMA: u32 = 1;
const MAX_DOCUMENT_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Chat,
    Proposal,
    Canonical,
}

pub struct Merge<'a> {
    pub source: Source,
    pub chat: Option<&'a str>,
    pub proposal: Option<&'a str>,
    pub before: &'a str,
    pub incoming: &'a str,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Changes {
    pub bases: Vec<String>,
    /// Union over every merge base, with renames represented by both paths.
    pub ours: BTreeSet<String>,
    pub theirs: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Started,
    Clean,
    Conflicted,
    Failed,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AttemptRecord {
    pub schema: u32,
    pub attempt: String,
    pub incident: String,
    pub source: Source,
    pub chat: Option<String>,
    pub proposal: Option<String>,
    pub before: String,
    pub incoming: String,
    pub started_unix_ms: u64,
    pub ended_unix_ms: Option<u64>,
    pub git_version: String,
    pub changes: Option<Changes>,
    pub changes_error: Option<String>,
    pub outcome: Outcome,
    pub conflict_paths: Option<BTreeSet<String>>,
    pub resulting_commit: Option<String>,
}

pub struct Attempt {
    directory: PathBuf,
    record: AttemptRecord,
}

fn now() -> u64 {
    seeddesk_core::clock::wall_unix_millis()
}

fn exact_commit(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub fn incident(before: &str, incoming: &str) -> Result<String> {
    ensure!(
        exact_commit(before) && exact_commit(incoming),
        "merge history needs exact commits"
    );
    let mut pair = [before, incoming];
    pair.sort_unstable();
    Ok(seeddesk_core::digest::hex(Sha256::digest(
        pair.join("\n").as_bytes(),
    )))
}

fn git_bytes(git: &impl GitReads, args: &[&str]) -> Result<Vec<u8>> {
    let answer = git.read(args)?;
    ensure!(
        answer.code == Some(0),
        "merge history Git read failed: {}",
        args[0]
    );
    Ok(answer.stdout)
}

fn git_text(git: &impl GitReads, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8(git_bytes(git, args)?)?.trim().to_owned())
}

fn paths(git: &impl GitReads, args: &[&str]) -> Result<BTreeSet<String>> {
    // Never silently truncate or replace a filename. Missing coverage is
    // explicit if Git's names cannot be represented by this schema.
    let bytes = git_bytes(git, args)?;
    ensure!(
        bytes.is_empty() || bytes.last() == Some(&0),
        "unterminated Git path list"
    );
    Ok(std::str::from_utf8(&bytes)?
        .split_terminator('\0')
        .map(str::to_owned)
        .collect())
}

fn changes(git: &impl GitReads, before: &str, incoming: &str) -> Result<Changes> {
    let bases = git_text(git, &["merge-base", "--all", before, incoming])?
        .lines()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    ensure!(!bases.is_empty(), "merge inputs have no common base");
    let mut result = Changes {
        bases,
        ours: BTreeSet::new(),
        theirs: BTreeSet::new(),
    };
    for base in &result.bases {
        for (tip, target) in [(before, &mut result.ours), (incoming, &mut result.theirs)] {
            target.extend(paths(
                git,
                &[
                    "diff",
                    "--no-ext-diff",
                    "--no-renames",
                    "--name-only",
                    "-z",
                    base,
                    tip,
                    "--",
                ],
            )?);
        }
    }
    Ok(result)
}

pub fn directory(shared: &Path) -> Result<PathBuf> {
    let directory = shared.join(DIRECTORY_NAME);
    for path in [
        &directory,
        &directory.join("attempts"),
        &directory.join("resolutions"),
        &directory.join("pending"),
    ] {
        match fs::create_dir(path) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error).context("create merge history directory"),
        }
        ensure!(
            fs::symlink_metadata(path)?.is_dir(),
            "merge history needs a real directory"
        );
    }
    Ok(directory)
}

fn write_document(path: &Path, record: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(record)?;
    ensure!(
        (bytes.len() as u64) < MAX_DOCUMENT_BYTES,
        "merge history document is too large"
    );
    let parent = path
        .parent()
        .context("merge history document has no parent")?;
    let temporary = parent.join(format!(".{}.tmp", Uuid::new_v4()));
    let result = (|| {
        #[allow(clippy::disallowed_methods)]
        // host-open: O_CREAT | O_EXCL makes a new file and never opens one put there, so it cannot wait
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&temporary)?;
        file.write_all(&bytes)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        #[allow(clippy::disallowed_methods)]
        // host-open: the merge history in the shared state, which every sandbox masks or sees read-only
        fs::File::open(parent)?.sync_all()?;
        Ok(())
    })();
    let _ = fs::remove_file(temporary);
    result
}

fn read_document<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    #[allow(clippy::disallowed_methods)]
    // host-open: the merge history in the shared state, which every sandbox masks or sees read-only
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    ensure!(
        file.metadata()?.is_file(),
        "merge history document is not a regular file"
    );
    let mut bytes = Vec::new();
    file.take(MAX_DOCUMENT_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        (bytes.len() as u64) <= MAX_DOCUMENT_BYTES,
        "merge history document is too large"
    );
    Ok(serde_json::from_slice(&bytes)?)
}

/// Call immediately before the owned Git merge. A failure is diagnostic only.
pub fn start(git: &impl GitReads, shared: &Path, merge: Merge<'_>) -> Result<Attempt> {
    let directory = directory(shared)?;
    let incident = incident(merge.before, merge.incoming)?;
    let changes = changes(git, merge.before, merge.incoming);
    let changes_error = changes.as_ref().err().map(|error| format!("{error:#}"));
    let attempt = Attempt {
        directory,
        record: AttemptRecord {
            schema: SCHEMA,
            attempt: Uuid::new_v4().to_string(),
            incident,
            source: merge.source,
            chat: merge.chat.map(str::to_owned),
            proposal: merge.proposal.map(str::to_owned),
            before: merge.before.to_owned(),
            incoming: merge.incoming.to_owned(),
            started_unix_ms: now(),
            ended_unix_ms: None,
            git_version: git_text(git, &["--version"])?,
            changes: changes.ok(),
            changes_error,
            outcome: Outcome::Started,
            conflict_paths: None,
            resulting_commit: None,
        },
    };
    attempt.save()?;
    Ok(attempt)
}

impl Attempt {
    fn save(&self) -> Result<()> {
        write_document(
            &self
                .directory
                .join("attempts")
                .join(format!("{}.json", self.record.attempt)),
            &self.record,
        )
    }

    /// Capture the index before any abort, reset, delegation or repair.
    pub fn finish(mut self, git: &impl GitReads, success: bool) -> Result<()> {
        let conflicts = paths(
            git,
            &[
                "diff",
                "--no-ext-diff",
                "--name-only",
                "--diff-filter=U",
                "-z",
                "--",
            ],
        )?;
        self.record.outcome = if success {
            Outcome::Clean
        } else if conflicts.is_empty() {
            Outcome::Failed
        } else {
            Outcome::Conflicted
        };
        self.record.conflict_paths = Some(conflicts);
        self.record.ended_unix_ms = Some(now());
        if success {
            self.record.resulting_commit = Some(git_text(git, &["rev-parse", "HEAD"])?);
        }
        self.save()?;
        if self.record.source == Source::Chat && self.record.outcome == Outcome::Conflicted {
            if let Some(chat) = &self.record.chat {
                let pending = pending_directory(&self.directory, chat);
                match fs::create_dir(&pending) {
                    Ok(()) => (),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
                    Err(error) => return Err(error.into()),
                }
                ensure!(
                    fs::symlink_metadata(&pending)?.is_dir(),
                    "pending merges need a real directory"
                );
                write_document(
                    &pending.join(format!("{}.json", self.record.attempt)),
                    &self.record.attempt,
                )?;
            }
        }
        Ok(())
    }
}

fn pending_directory(directory: &Path, chat: &str) -> PathBuf {
    let key = seeddesk_core::digest::hex(Sha256::digest(chat.as_bytes()));
    directory.join("pending").join(key)
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Resolution {
    pub schema: u32,
    pub incident: String,
    pub observed_unix_ms: u64,
    /// The clean commit observed to contain both inputs; it may include work
    /// committed after the merge resolution. It is not a measured end time.
    pub containing_commit: Option<String>,
    pub outcome: String,
}

pub fn resolved(shared: &Path, before: &str, incoming: &str, commit: &str) -> Result<()> {
    ensure!(
        exact_commit(commit),
        "merge resolution needs an exact commit"
    );
    write_resolution(
        &directory(shared)?,
        Resolution {
            schema: SCHEMA,
            incident: incident(before, incoming)?,
            observed_unix_ms: now(),
            containing_commit: Some(commit.to_owned()),
            outcome: "resolved".to_owned(),
        },
    )
}

fn write_resolution(directory: &Path, resolution: Resolution) -> Result<()> {
    write_document(
        &directory
            .join("resolutions")
            .join(format!("{}.json", Uuid::new_v4())),
        &resolution,
    )
}

/// Observe a chat's pending owned merge only after its normal inspection says
/// clean. This survives a host restart and does not scan permanent history.
pub fn observe_chat(git: &impl GitReads, shared: &Path, chat: &str, head: &str) -> Result<()> {
    let directory = shared.join(DIRECTORY_NAME);
    let pending = pending_directory(&directory, chat);
    if !pending.try_exists()? {
        return Ok(());
    }
    for entry in fs::read_dir(pending)? {
        let path = entry?.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            observe_pending(git, &directory, &path, head)?;
        }
    }
    Ok(())
}

fn observe_pending(
    git: &impl GitReads,
    directory: &Path,
    pending: &Path,
    head: &str,
) -> Result<()> {
    let attempt: String = read_document(pending)?;
    ensure!(
        Uuid::parse_str(&attempt).is_ok(),
        "invalid pending merge identity"
    );
    let record: AttemptRecord =
        read_document(&directory.join("attempts").join(format!("{attempt}.json")))?;
    let merging = git.read(&["rev-parse", "--verify", "-q", "MERGE_HEAD"])?;
    if merging.code == Some(0) {
        return Ok(());
    }
    ensure!(
        merging.code == Some(1),
        "could not inspect pending merge state"
    );
    let contains = |oid: &str| -> Result<bool> {
        let answer = git.read(&["merge-base", "--is-ancestor", oid, head])?;
        ensure!(
            matches!(answer.code, Some(0 | 1)),
            "could not inspect merge ancestry"
        );
        Ok(answer.code == Some(0))
    };
    let outcome = if contains(&record.before)? && contains(&record.incoming)? {
        "resolved"
    } else if head == record.before {
        "aborted"
    } else {
        return Ok(());
    };
    // The provider may still be writing beside this observation.
    if git_text(git, &["rev-parse", "HEAD"])? != head
        || !git_bytes(
            git,
            &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
        )?
        .is_empty()
    {
        return Ok(());
    }
    write_resolution(
        directory,
        Resolution {
            schema: SCHEMA,
            incident: record.incident,
            observed_unix_ms: now(),
            containing_commit: (outcome == "resolved").then(|| head.to_owned()),
            outcome: outcome.to_owned(),
        },
    )?;
    match fs::remove_file(pending) {
        Ok(()) => (),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests;
