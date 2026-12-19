//! Declared child evidence is published before its report can enable archival.
//! Reuse the retained-output store, sandbox view, backup and lossless lifecycle.

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};

use super::output_log::{
    agent_gate_log_path, DIAGNOSTIC_LOG_DIRECTORY, GATE_LOG_DIRECTORY_NAME, GATE_LOG_FOOTER_MARKER,
    GATE_LOG_HEADER_MARKER, MAX_RETAINED_LOG_BYTES,
};

pub const MAX_HANDOFF_DIAGNOSTICS: usize = 8;
pub const MAX_HANDOFF_MEASUREMENTS: usize = 4;
pub const MAX_HANDOFF_MEASUREMENT_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticDeclaration {
    pub attempt: String,
    /// Worktree-relative JSON produced by this attempt; association is declared
    /// by the child, rather than inferred or certified by the broker.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub measurements: Vec<String>,
}

pub fn validate_diagnostic_declarations(items: &[DiagnosticDeclaration]) -> Result<()> {
    ensure!(
        items.len() <= MAX_HANDOFF_DIAGNOSTICS,
        "Declare at most {MAX_HANDOFF_DIAGNOSTICS} diagnostic attempts."
    );
    let mut attempts = BTreeSet::new();
    for item in items {
        crate::validate_chat_identity(&item.attempt)?;
        ensure!(attempts.insert(&item.attempt), "Declare each attempt once.");
        ensure!(
            item.measurements.len() <= MAX_HANDOFF_MEASUREMENTS,
            "Declare at most {MAX_HANDOFF_MEASUREMENTS} measurement files per attempt."
        );
        let mut paths = BTreeSet::new();
        for path in &item.measurements {
            ensure!(
                path.len() <= 512 && paths.insert(path),
                "Measurement paths must be unique and at most 512 bytes."
            );
            ensure!(Path::new(path).components().all(|part| matches!(part, Component::Normal(_)))
                && path.starts_with(".artifacts/") && path.ends_with(".json"), // gate-output: checks declared names; each is read through open_bounded_owned_file
                "Measurements must name JSON files below .artifacts using normal relative path components.");
        }
    }
    Ok(())
}

/// Names share the existing output-store custody without masquerading as gates.
pub fn handoff_name_parts(name: &str) -> Option<(&str, &str)> {
    let (chat, rest) = name.split_once(".evidence-")?;
    let (attempt, rest) = rest.split_once('-')?;
    let hash = rest
        .strip_suffix(".log")
        .or_else(|| rest.strip_suffix(".json"))?;
    (crate::is_chat_identity(chat)
        && crate::is_chat_identity(attempt)
        && hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
    .then_some((chat, attempt))
}

/// Open each directory by descriptor: neither leaf nor ancestor symlinks may
/// turn an artifact declaration into a read outside this chat's worktree.
fn read_artifact(worktree: &Path, relative: &str, maximum: u64) -> Result<Vec<u8>> {
    let mut directory = crate::open_pinned_workspace_directory(worktree, "diagnostic worktree")?;
    let components: Vec<_> = Path::new(relative).components().collect();
    ensure!(
        !components.is_empty()
            && components
                .iter()
                .all(|part| matches!(part, Component::Normal(_))),
        "Use a normal worktree-relative artifact path."
    );
    for component in &components[..components.len() - 1] {
        directory = crate::open_pinned_workspace_directory(
            &crate::pinned_directory_path(&directory).join(component.as_os_str()),
            "diagnostic artifact directory",
        )?;
    }
    let path =
        crate::pinned_directory_path(&directory).join(components.last().unwrap().as_os_str());
    let mut file = crate::open_bounded_owned_file(&path, maximum, "declared diagnostic artifact")?;
    let before = file.metadata()?;
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(maximum + 1)
        .read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    ensure!(
        bytes.len() as u64 == before.len()
            && before.len() <= maximum
            && before.dev() == after.dev()
            && before.ino() == after.ino()
            && before.len() == after.len()
            && before.mtime() == after.mtime()
            && before.mtime_nsec() == after.mtime_nsec()
            && before.ctime() == after.ctime()
            && before.ctime_nsec() == after.ctime_nsec(),
        "The declared diagnostic artifact changed while being retained."
    );
    Ok(bytes)
}

fn publish(
    shared: &Path,
    chat: &str,
    attempt: &str,
    extension: &str,
    bytes: &[u8],
) -> Result<Value> {
    let hash = seeddesk_core::digest::hex(Sha256::digest(bytes));
    let name = format!("{chat}.evidence-{attempt}-{hash}.{extension}");
    let directory = crate::create_or_verify_real_subdirectory(
        shared,
        Path::new(GATE_LOG_DIRECTORY_NAME),
        "retained diagnostic evidence",
    )?;
    let _references = seeddesk_core::lock_diagnostics::diagnostic_reference_publication(shared)?;
    let path = directory.join(&name);
    let temporary = directory.join(format!(".retaining-{}", uuid::Uuid::new_v4().simple()));
    let result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.set_permissions(fs::Permissions::from_mode(0o400))?;
        file.sync_all()?;
        match fs::hard_link(&temporary, &path) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                // Idempotent retries reuse only the exact immutable content.
                let mut existing = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
                    .open(&path)?;
                let metadata = existing.metadata()?;
                ensure!(
                    metadata.is_file()
                        && metadata.uid() == unsafe { libc::geteuid() }
                        && metadata.len() == bytes.len() as u64,
                    "The retained evidence file is unsafe or has changed."
                );
                let mut original = Vec::new();
                Read::by_ref(&mut existing)
                    .take(MAX_RETAINED_LOG_BYTES + 1)
                    .read_to_end(&mut original)?;
                ensure!(
                    original == bytes,
                    "The retained evidence name already holds different content."
                );
            }
            Err(error) => return Err(error.into()),
        }
        fs::remove_file(&temporary)?;
        File::open(&directory)?.sync_all()?;
        crate::publish_gate_log_to_agent_view(shared, &path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result?;
    Ok(json!({"path": agent_gate_log_path(shared, &name), "sha256": hash, "bytes": bytes.len()}))
}

/// Only complete, identity-matching logs are handed over. No failed custody
/// operation can publish a report which would let automatic archive race it.
pub fn retain_child_diagnostics(
    shared: &Path,
    worktree: &Path,
    chat: &str,
    declarations: &[DiagnosticDeclaration],
) -> Result<Option<PathBuf>> {
    validate_diagnostic_declarations(declarations)?;
    if declarations.is_empty() {
        return Ok(None);
    }
    crate::validate_chat_identity(chat)?;
    let mut diagnostics = Vec::new();
    for item in declarations {
        let relative = format!("{DIAGNOSTIC_LOG_DIRECTORY}/{}.log", item.attempt);
        let bytes = read_artifact(worktree, &relative, MAX_RETAINED_LOG_BYTES)?;
        let text = std::str::from_utf8(&bytes).context("diagnostic log is not UTF-8")?;
        let header: Value = serde_json::from_str(
            text.lines()
                .next()
                .and_then(|line| line.strip_prefix(&format!("{GATE_LOG_HEADER_MARKER} ")))
                .context("diagnostic log has no header")?,
        )?;
        let footer: Value = serde_json::from_str(
            text.lines()
                .last()
                .and_then(|line| line.strip_prefix(&format!("{GATE_LOG_FOOTER_MARKER} ")))
                .context(
                    "diagnostic log is unfinished; wait for its terminal verdict before reporting",
                )?,
        )?;
        ensure!(header["chat"] == chat && header["attempt"] == item.attempt
            && matches!(header["operation"].as_str(), Some("focused_command" | "focused_vm_vkms" | "focused_vm_full" | "focused_vm_desktop" | "focused_vm_mutator" | "vm_lab" | "vm_lab_fault_twins" | "test_all_profile" | "test_all_profile_heavy" | "fresh_install"))
            && header["commit"].as_str().is_some_and(crate::coordinator_tools::is_commit)
            && matches!(footer["result"].as_str(), Some("passed" | "failed" | "cancelled" | "interrupted" | "error" | "host_unusable")),
            "The declared log must identify this child's diagnostic attempt, source and terminal verdict.");
        let output = publish(shared, chat, &item.attempt, "log", &bytes)?;
        let mut measurements = Vec::new();
        for relative in &item.measurements {
            let bytes = read_artifact(worktree, relative, MAX_HANDOFF_MEASUREMENT_BYTES)?;
            let _: Value =
                serde_json::from_slice(&bytes).context("declared measurement is not JSON")?;
            let mut retained = publish(shared, chat, &item.attempt, "json", &bytes)?;
            retained["original_path"] = json!(relative);
            measurements.push(retained);
        }
        diagnostics.push(json!({"header": header, "footer": footer, "output": output,
            "measurements": measurements, "measurement_association": "declared by child"}));
    }
    let manifest = serde_json::to_vec_pretty(&json!({"schema": 1, "chat": chat,
        "diagnostics": diagnostics, "acceptance": false,
        "source_note": "Diagnostic headers identify the request commit. Focused Cargo SEEDDESK_FOCUSED_SOURCE records identify observed phase sources, including dirty or mixed inputs; a missing receipt does not identify compiled source. Retention grants no gate acceptance."}))?;
    ensure!(
        manifest.len() as u64 <= MAX_HANDOFF_MEASUREMENT_BYTES,
        "The diagnostic manifest exceeds its byte budget."
    );
    let retained = publish(shared, chat, &declarations[0].attempt, "json", &manifest)?;
    Ok(Some(PathBuf::from(retained["path"].as_str().unwrap())))
}

#[cfg(test)]
#[path = "handoff_tests.rs"]
mod tests;
