//! Stable placement intent, independent of transcript publication and payload migration.

use super::{
    artifacts::{ensure_directory, validate_identity, validate_owned_path},
    completion::ChatDone,
    validate_mutator_worktree_storage_marker,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

pub const DIRECTORY: &str = "mutator-placement";
pub const ALLOWANCE_LIFETIME_MS: u64 = 60 * 60 * 1000;

/// Persist separately so older hosts can still read the original placement
/// record (which deliberately rejects unknown fields). No periodic writes.
#[derive(Deserialize, Serialize)]
struct AllowanceBirth {
    created_unix_ms: u64,
}

fn birth_path(common: &Path, identity: &str) -> Result<PathBuf> {
    Ok(path(common, identity)?.with_extension("birth-v1"))
}

/// Immutable creation times are cached; a not-yet-published header is retried.
fn created_unix_ms(common: &Path, identity: &str) -> Option<u64> {
    use std::{
        collections::BTreeMap,
        sync::{LazyLock, Mutex},
    };
    static CREATED: LazyLock<Mutex<BTreeMap<PathBuf, u64>>> =
        LazyLock::new(|| Mutex::new(BTreeMap::new()));
    let birth = birth_path(common, identity).ok()?;
    let mut cache = CREATED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(created) = cache.get(&birth) {
        return Some(*created);
    }
    let created = read::<AllowanceBirth>(&birth)
        .ok()
        .flatten()
        .map(|v| v.created_unix_ms)
        .or_else(|| {
            // Legacy chats retain their original age, including across restart.
            #[derive(Deserialize)]
            struct Header {
                kind: String,
                uuid: String,
                created_unix_ms: u64,
            }
            let log = common
                .join("seeddesk")
                .join(crate::merge_manager_protocol::MUTATOR_CHAT_STORE_DIRECTORY)
                .join(format!("{identity}.jsonl"));
            #[allow(clippy::disallowed_methods)]
            // host-open: opens with O_NONBLOCK and checks the descriptor, so it never waits
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
                .open(log)
                .ok()?;
            if !file.metadata().ok()?.is_file() {
                return None;
            }
            let mut line = String::new();
            BufReader::new(file).take(65537).read_line(&mut line).ok()?;
            if line.len() > 65536 || !line.ends_with('\n') {
                return None;
            }
            let header: Header = serde_json::from_str(&line).ok()?;
            (header.kind == "created" && header.uuid == identity).then_some(header.created_unix_ms)
        })?;
    cache.insert(birth, created);
    Some(created)
}

/// A speculative placement allowance, not a promise about a chat's lifetime
/// footprint. Future timestamps (clock rollback) retain at most the initial amount.
pub fn allowance_at(created: u64, now: u64) -> u64 {
    let remaining = ALLOWANCE_LIFETIME_MS.saturating_sub(now.saturating_sub(created));
    (u128::from(super::artifacts::CHAT_GROWTH_TARGET_BYTES) * u128::from(remaining)
        / u128::from(ALLOWANCE_LIFETIME_MS)) as u64
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ChatPlacement {
    pub schema: u32,
    pub worktree: PathBuf,
    pub stage: Option<String>,
}

pub fn path(common: &Path, identity: &str) -> Result<PathBuf> {
    validate_identity(identity)?;
    Ok(common
        .join("seeddesk")
        .join(DIRECTORY)
        .join(format!("{identity}.json")))
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    if !validate_owned_path(path)? {
        return Ok(None);
    }
    #[allow(clippy::disallowed_methods)]
    // host-open: opens with O_NONBLOCK and checks the descriptor, so it never waits
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= 8192,
        "invalid placement metadata"
    );
    let mut bytes = Vec::new();
    file.take(8193).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 8192, "placement metadata is too large");
    Ok(Some(serde_json::from_slice(&bytes)?))
}

pub fn get(common: &Path, identity: &str) -> Result<Option<ChatPlacement>> {
    let Some(record): Option<ChatPlacement> = read(&path(common, identity)?)? else {
        return Ok(None);
    };
    ensure!(record.schema == 1, "unsupported chat placement");
    let storage = record
        .worktree
        .parent()
        .context("chat placement has no storage")?;
    // A retained location may be disconnected. The private record remains
    // advisory placement evidence; every actual write separately validates
    // the current repository marker, including reserve() below.
    ensure!(
        record.worktree.is_absolute()
            && !record
                .worktree
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir))
            && storage
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|name| name == super::MUTATOR_WORKTREE_STORAGE_ROOT_NAME),
        "invalid chat placement path"
    );
    let leaf = record
        .worktree
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    ensure!(
        leaf.strip_prefix("chat-")
            .and_then(|s| s.strip_suffix(&format!("-{identity}")))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())),
        "chat placement names another chat"
    );
    Ok(Some(record))
}

/// Called while creation holds the placement claim, after its stage or directory exists.
pub fn reserve(common: &Path, identity: &str, worktree: &Path, stage: Option<&str>) -> Result<()> {
    validate_mutator_worktree_storage_marker(
        worktree.parent().context("chat placement has no storage")?,
        common,
    )?;
    if let Some(existing) = get(common, identity)? {
        ensure!(
            existing.worktree == worktree,
            "chat placement cannot change"
        );
        return Ok(());
    }
    let destination = path(common, identity)?;
    let directory = ensure_directory(destination.parent().expect("placement has a parent"))?;
    let record = ChatPlacement {
        schema: 1,
        worktree: worktree.to_path_buf(),
        stage: stage.map(str::to_owned),
    };
    let birth_path = birth_path(common, identity)?;
    if read::<AllowanceBirth>(&birth_path)?.is_none() {
        let mut birth = seeddesk_atomic_file::Replacing::create(birth_path)?;
        birth
            .file()
            .set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        serde_json::to_writer(
            &mut birth,
            &AllowanceBirth {
                created_unix_ms: seeddesk_core::clock::wall_unix_millis(),
            },
        )?;
        birth.commit_synced_with_ancestors()?;
    }
    let mut publication = seeddesk_atomic_file::Replacing::create(&destination)?;
    publication
        .file()
        .set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    serde_json::to_writer(&mut publication, &record)?;
    publication.commit_synced_with_ancestors()?;
    #[allow(clippy::disallowed_methods)]
    // host-open: a placement record in the shared state, which every sandbox masks or sees read-only
    File::open(directory)?.sync_all()?;
    get(common, identity)?.context("chat placement was not published")?;
    Ok(())
}

pub fn inventory(common: &Path) -> Result<Vec<(String, ChatPlacement)>> {
    let directory = common.join("seeddesk").join(DIRECTORY);
    if !validate_owned_path(&directory)? {
        return Ok(Vec::new());
    }
    let mut records = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(identity) = name.to_str().and_then(|s| s.strip_suffix(".json")) else {
            continue;
        };
        if validate_identity(identity).is_err() {
            continue;
        }
        if let Some(record) = get(common, identity)? {
            records.push((identity.to_owned(), record));
        }
    }
    Ok(records)
}

/// A valid done flag releases the speculative allowance. Remaining job writes
/// are accounted separately by the pool's live leases and never age-decayed.
pub fn growth_bytes(common: &Path, identity: &str) -> u64 {
    growth_bytes_at(common, identity, seeddesk_core::clock::wall_unix_millis())
}

pub fn growth_bytes_at(common: &Path, identity: &str, now: u64) -> u64 {
    if validate_identity(identity).is_err() {
        return super::artifacts::CHAT_GROWTH_TARGET_BYTES;
    }
    let store = common
        .join("seeddesk")
        .join(crate::merge_manager_protocol::MUTATOR_CHAT_STORE_DIRECTORY);
    let done = read::<ChatDone>(&store.join(format!("{identity}.done-v1")))
        .ok()
        .flatten()
        .filter(|done| done.validate().is_ok());
    if done.is_some() {
        0
    } else {
        created_unix_ms(common, identity)
            .map_or(super::artifacts::CHAT_GROWTH_TARGET_BYTES, |created| {
                allowance_at(created, now)
            })
    }
}

/// Retire only an abandoned writer's exact reservation, never a ready publication.
pub fn cancel_stage(common: &Path, identity: &str, stage: &str) -> Result<()> {
    let Some(record) = get(common, identity)? else {
        return Ok(());
    };
    let log = common
        .join("seeddesk")
        .join(crate::merge_manager_protocol::MUTATOR_CHAT_STORE_DIRECTORY)
        .join(format!("{identity}.jsonl"));
    if record.stage.as_deref() == Some(stage)
        && !log.try_exists()?
        && !record.worktree.try_exists()?
    {
        let path = path(common, identity)?;
        fs::remove_file(&path)?;
        match fs::remove_file(birth_path(common, identity)?) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        #[allow(clippy::disallowed_methods)]
        // host-open: a placement record in the shared state, which every sandbox masks or sees read-only
        File::open(path.parent().expect("placement has a parent"))?.sync_all()?;
    }
    Ok(())
}

/// Called by deletion while holding the creation/placement claim. Payload
/// routing and peak summaries remain independent restoration/history records.
pub fn retire(common: &Path, identity: &str) -> Result<()> {
    let path = path(common, identity)?;
    if get(common, identity)?.is_some() {
        fs::remove_file(&path)?;
        match fs::remove_file(birth_path(common, identity)?) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        #[allow(clippy::disallowed_methods)]
        // host-open: a placement record in the shared state, which every sandbox masks or sees read-only
        File::open(path.parent().expect("placement has a parent"))?.sync_all()?;
    }
    Ok(())
}
