//! Managed X-server recipe identity and verified cache seeding.

use crate::gate::artifacts::canonical::owned_real_directory_is_present;
use crate::workspace::{Create, HeldDirectory};
use crate::ChatWorkspace;
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::desktop_protocol::MAX_GENERATION_ARTIFACT_BYTES;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

/// Seeds a chat worktree's X server cache from a canonical gate build to avoid recompiling X server
/// and Mesa from source; entries are keyed by recipe-bytes digest with SHA-256 receipt verification
/// so torn or stale state falls back to a cold build. Returns Ok(None) when no source offers the
/// entry (ordinary state, not an error).
pub fn seed_managed_x_server_cache(workspace: &ChatWorkspace) -> Result<Option<&'static str>> {
    let Some(identity) = managed_x_server_recipe_identity(&workspace.path)? else {
        return Ok(None);
    };

    let mut sources = Vec::new();
    if let Some(integration) =
        crate::workspace::trusted_integration_worktree(&workspace.common_git_directory)?
    {
        if owned_real_directory_is_present(&integration, "merge-manager integration worktree")? {
            sources.push((integration, "merge-manager validated integration worktree"));
        }
    }
    sources.push((workspace.canonical_root.clone(), "canonical checkout"));

    let mut rejected = Vec::new();
    for (checkout, label) in sources {
        match copy_managed_x_server_entry(&checkout, &workspace.path, &identity) {
            Ok(true) => return Ok(Some(label)),
            Ok(false) => {}
            Err(error) => rejected.push(format!("{label}: {error:#}")),
        }
    }
    if rejected.is_empty() {
        return Ok(None);
    }
    bail!(
        "no checkout offered this recipe's built X server: {}",
        rejected.join("; ")
    )
}

/// Write the server before the receipt so an interrupted copy is treated as a cache miss.
fn write_managed_x_server_entry(
    server: &mut File,
    server_metadata: &fs::Metadata,
    expected_digest: &str,
    receipt_bytes: &[u8],
    entry: &HeldDirectory,
) -> Result<()> {
    let mut output = entry
        .create_new(MANAGED_X_SERVER_ARTIFACT_NAME, 0o755)
        .context("create seeded X server")?;
    let mut hasher = Sha256::new();
    let mut copied = 0_u64;
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let read = server.read(&mut buffer).context("read built X server")?;
        if read == 0 {
            break;
        }
        copied += read as u64;
        ensure!(
            copied <= server_metadata.len(),
            "built X server changed length while being copied"
        );
        hasher.update(&buffer[..read]);
        output
            .write_all(&buffer[..read])
            .context("write seeded X server")?;
    }
    ensure!(
        copied == server_metadata.len(),
        "built X server changed length while being copied"
    );
    ensure!(
        seeddesk_core::digest::hex(hasher.finalize()) == expected_digest,
        "built X server does not match the receipt it was copied with"
    );
    let mut receipt = entry
        .create_new(MANAGED_X_SERVER_RECEIPT_NAME, 0o644)
        .context("create seeded X server receipt")?;
    receipt
        .write_all(receipt_bytes)
        .context("write seeded X server receipt")?;
    Ok(())
}

/// Takes no canonical lock; hashes the copied server against the pre-verified receipt to catch
/// concurrent rebuilds.
fn copy_managed_x_server_entry(checkout: &Path, worktree: &Path, identity: &str) -> Result<bool> {
    let Some(entry) = managed_x_server_cache_entry(checkout, identity)? else {
        return Ok(false);
    };

    let receipt_path = entry.join(MANAGED_X_SERVER_RECEIPT_NAME);
    let mut receipt_file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&receipt_path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).context("open built X server receipt"),
    };
    let receipt_metadata = receipt_file.metadata()?;
    ensure!(
        receipt_metadata.is_file() && receipt_metadata.len() <= MAX_MANAGED_X_SERVER_RECEIPT_BYTES,
        "built X server receipt is not a bounded regular file"
    );
    let mut receipt_bytes = Vec::new();
    Read::by_ref(&mut receipt_file)
        .take(MAX_MANAGED_X_SERVER_RECEIPT_BYTES + 1)
        .read_to_end(&mut receipt_bytes)
        .context("read built X server receipt")?;
    let receipt: Value =
        serde_json::from_slice(&receipt_bytes).context("decode built X server receipt")?;
    ensure!(
        receipt.get("recipe").and_then(Value::as_str) == Some(identity),
        "built X server receipt belongs to another recipe"
    );
    let expected_digest = receipt
        .get("sha256")
        .and_then(Value::as_str)
        .context("built X server receipt omitted its server digest")?;
    ensure!(
        expected_digest.len() == 64
            && expected_digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "built X server receipt has an invalid server digest"
    );

    let server_path = entry.join(MANAGED_X_SERVER_ARTIFACT_NAME);
    let mut server = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&server_path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).context("open built X server"),
    };
    let server_metadata = server.metadata()?;
    ensure!(
        server_metadata.is_file() && server_metadata.len() <= MAX_GENERATION_ARTIFACT_BYTES,
        "built X server is not a bounded regular file"
    );

    // Chat processes write the worktree, so use HeldDirectory to avoid following symlinks.
    let mut cache = HeldDirectory::open(worktree, "chat worktree")?;
    for component in Path::new(MANAGED_X_SERVER_CACHE_RELATIVE).components() {
        cache = cache
            .child(component, Create::IfMissing)
            .context("open the seeded X server cache")?;
    }
    let Some(entry) = cache
        .create_new_child(identity, 0o777)
        .context("create seeded X server cache entry")?
    else {
        return Ok(false);
    };
    if let Err(error) = write_managed_x_server_entry(
        &mut server,
        &server_metadata,
        expected_digest,
        &receipt_bytes,
        &entry,
    ) {
        let _ = entry.remove_file(MANAGED_X_SERVER_ARTIFACT_NAME);
        let _ = entry.remove_file(MANAGED_X_SERVER_RECEIPT_NAME);
        let _ = cache.remove_empty_folder(identity);
        return Err(error);
    }
    Ok(true)
}

fn managed_x_server_cache_entry(checkout: &Path, identity: &str) -> Result<Option<PathBuf>> {
    let mut current = checkout.to_path_buf();
    for component in Path::new(MANAGED_X_SERVER_CACHE_RELATIVE).components() {
        current.push(component);
        if !owned_real_directory_is_present(&current, "managed X server cache component")? {
            return Ok(None);
        }
    }
    current.push(identity);
    if !owned_real_directory_is_present(&current, "built X server cache entry")? {
        return Ok(None);
    }
    Ok(Some(current))
}

pub fn managed_x_server_recipe_identity(worktree: &Path) -> Result<Option<String>> {
    let path = worktree.join(MANAGED_X_SERVER_RECIPE_RELATIVE);
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("open this worktree's managed X server recipe"),
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= MAX_MANAGED_X_SERVER_RECIPE_BYTES,
        "managed X server recipe is not a bounded regular file"
    );
    let mut recipe = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_MANAGED_X_SERVER_RECIPE_BYTES + 1)
        .read_to_end(&mut recipe)
        .context("read this worktree's managed X server recipe")?;
    let mut digest = Sha256::new();
    digest.update(MANAGED_X_SERVER_RECIPE_MAGIC);
    digest.update(&recipe);
    Ok(Some(seeddesk_core::digest::hex(digest.finalize())))
}

/// The recipe is one Python file, far below this.
const MAX_MANAGED_X_SERVER_RECIPE_BYTES: u64 = 1024 * 1024;

/// A cache receipt is the recipe's pinned-source manifest, about 4 KiB today.
const MAX_MANAGED_X_SERVER_RECEIPT_BYTES: u64 = 64 * 1024;

pub const MANAGED_X_SERVER_RECEIPT_NAME: &str = "receipt.json";

pub const MANAGED_X_SERVER_ARTIFACT_NAME: &str = "Xwayland";

/// Must match the magic prefix hashed by recipe_identity in scripts/xwayland_server.py.
const MANAGED_X_SERVER_RECIPE_MAGIC: &[u8] = b"seeddesk-managed-x-server-v1\0";

const MANAGED_X_SERVER_RECIPE_RELATIVE: &str = "scripts/xwayland_server.py";

/// Where `scripts/xwayland_server.py` keeps its verified build cache,
/// relative to a checkout.
pub const MANAGED_X_SERVER_CACHE_RELATIVE: &str = "target/seeddesk-xwayland/build";
