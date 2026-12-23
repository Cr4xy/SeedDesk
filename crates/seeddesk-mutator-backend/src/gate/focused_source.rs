//! Diagnostic source observations. These are never proofs or build receipts.

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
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
    fn read(&self, root: &Path, arguments: &[&str]) -> Result<Vec<u8>> {
        use seeddesk_workflow::chat_range::GitReads;
        match self {
            Reader::Chat(git) => {
                let answer = git.read(arguments)?;
                ensure!(answer.code == Some(0), "cannot read diagnostic source");
                Ok(answer.stdout)
            }
            Reader::Clone => git(root, arguments),
        }
    }

    fn head(&self, root: &Path) -> Result<String> {
        let head = match self {
            Reader::Chat(git) => git.head()?,
            Reader::Clone => String::from_utf8(git(root, &["rev-parse", "HEAD"])?)?,
        };
        Ok(head.trim().to_owned())
    }

    /// Everything that differs from HEAD: staged, changed, deleted and
    /// untracked paths, with Git's two status letters before each.
    fn status(&self, root: &Path) -> Result<Vec<u8>> {
        let mut arguments = vec![
            "status",
            "--porcelain",
            "-z",
            "--untracked-files=all",
            "--no-renames",
        ];
        // A chat's reader always adds this itself.
        if matches!(self, Reader::Clone) {
            arguments.push("--ignore-submodules=dirty");
        }
        self.read(root, &arguments)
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

/// The mode and Git object id HEAD records for each path.
fn committed(tree: &[u8]) -> Result<BTreeMap<Vec<u8>, Vec<u8>>> {
    records(tree)
        .map(|record| {
            let tab = record
                .iter()
                .position(|byte| *byte == b'\t')
                .context("malformed tree entry")?;
            let mut fields = record[..tab].split(|byte| *byte == b' ');
            let (Some(mode), Some(_kind), Some(object), None) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                anyhow::bail!("malformed tree entry");
            };
            Ok((record[tab + 1..].to_vec(), entry(mode, object)))
        })
        .collect()
}

fn records(output: &[u8]) -> impl Iterator<Item = &[u8]> {
    output
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
}

fn entry(mode: &[u8], object: &[u8]) -> Vec<u8> {
    [mode, b"\0", object].concat()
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

/// The entry of one path as it stands in the worktree, or None where it is
/// gone. The object id is the one Git gives these exact bytes, so a commit of
/// them fingerprints alike.
fn worktree_entry(path: &Path) -> Result<Option<Vec<u8>>> {
    let before = match fs::symlink_metadata(path) {
        Ok(info) => info,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None)
        }
        Err(error) => return Err(error.into()),
    };
    let (mode, object) = if before.file_type().is_symlink() {
        let target = fs::read_link(path)?;
        let target = target.as_os_str().as_bytes();
        let mut blob = Sha1::blob(target.len() as u64);
        blob.update(target);
        ("120000", blob.finish())
    } else {
        ensure!(before.is_file(), "unsupported diagnostic source entry");
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)?;
        ensure!(
            stamp(&before) == stamp(&file.metadata()?),
            "source changed during collection"
        );
        let mut blob = Sha1::blob(before.len());
        let mut buffer = [0; 64 * 1024];
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            blob.update(&buffer[..count]);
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
            blob.finish(),
        )
    };
    ensure!(
        stamp(&before) == stamp(&fs::symlink_metadata(path)?),
        "source changed during collection"
    );
    Ok(Some(entry(
        mode.as_bytes(),
        seeddesk_core::digest::hex(object).as_bytes(),
    )))
}

/// HEAD's own tree names every clean file's content, so only paths that
/// differ from it are read. `scripts/focused_source.py` computes the same.
fn checkout(reader: &Reader<'_>, root: &Path) -> Result<Checkout> {
    let head = reader.head(root)?;
    let status = reader.status(root)?;
    let mut entries =
        committed(&reader.read(root, &["ls-tree", "-r", "-z", "--full-tree", head.as_str()])?)?;
    for record in records(&status) {
        let name = record.get(3..).context("malformed status entry")?;
        let path = root.join(std::ffi::OsStr::from_bytes(name));
        // A directory may stand where a deleted file was; its own files have
        // their own records.
        let replaced = record[..2].contains(&b'D') && path.is_dir() && !path.is_symlink();
        match (!replaced)
            .then(|| worktree_entry(&path))
            .transpose()?
            .flatten()
        {
            Some(entry) => entries.insert(name.to_vec(), entry),
            None => entries.remove(name),
        };
    }
    ensure!(
        status == reader.status(root)? && head == reader.head(root)?,
        "source changed during collection"
    );
    let mut digest = Sha256::new();
    digest.update(b"seeddesk-focused-source-v2\0");
    for (name, entry) in &entries {
        digest.update(name);
        digest.update(b"\0");
        digest.update(entry);
        digest.update(b"\0");
    }
    Ok(Checkout {
        head,
        fingerprint: seeddesk_core::digest::hex(digest.finalize()),
        dirty: !status.is_empty(),
    })
}

/// SHA-1 as Git names blobs with it: an identity to compare with the ids in
/// HEAD's tree, never a protection against forged content.
struct Sha1 {
    state: [u32; 5],
    block: [u8; 64],
    filled: usize,
    length: u64,
}

impl Sha1 {
    /// The hash of a blob of `length` bytes, its header already taken.
    fn blob(length: u64) -> Self {
        let mut hash = Self {
            state: [
                0x6745_2301,
                0xefcd_ab89,
                0x98ba_dcfe,
                0x1032_5476,
                0xc3d2_e1f0,
            ],
            block: [0; 64],
            filled: 0,
            length: 0,
        };
        hash.update(format!("blob {length}\0").as_bytes());
        hash
    }

    fn update(&mut self, mut bytes: &[u8]) {
        self.length += bytes.len() as u64;
        while !bytes.is_empty() {
            let taken = bytes.len().min(64 - self.filled);
            self.block[self.filled..self.filled + taken].copy_from_slice(&bytes[..taken]);
            self.filled += taken;
            bytes = &bytes[taken..];
            if self.filled == 64 {
                self.compress();
                self.filled = 0;
            }
        }
    }

    fn finish(mut self) -> [u8; 20] {
        let bits = self.length * 8;
        self.update(&[0x80]);
        while self.filled != 56 {
            self.update(&[0]);
        }
        self.update(&bits.to_be_bytes());
        let mut digest = [0; 20];
        for (bytes, word) in digest.as_chunks_mut::<4>().0.iter_mut().zip(self.state) {
            *bytes = word.to_be_bytes();
        }
        digest
    }

    fn compress(&mut self) {
        let mut words = [0_u32; 80];
        for (word, bytes) in words.iter_mut().zip(self.block.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        for index in 16..80 {
            words[index] =
                (words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16])
                    .rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = self.state;
        for (index, word) in words.into_iter().enumerate() {
            let (mixed, constant) = match index {
                0..20 => ((b & c) | (!b & d), 0x5a82_7999),
                20..40 => (b ^ c ^ d, 0x6ed9_eba1),
                40..60 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6_u32),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(mixed)
                .wrapping_add(e)
                .wrapping_add(constant)
                .wrapping_add(word);
            (a, b, c, d, e) = (next, a, b.rotate_left(30), c, d);
        }
        for (held, added) in self.state.iter_mut().zip([a, b, c, d, e]) {
            *held = held.wrapping_add(added);
        }
    }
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
