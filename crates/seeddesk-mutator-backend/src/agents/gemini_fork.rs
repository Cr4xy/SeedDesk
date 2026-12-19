//! Antigravity CLI (`agy`) native terminal-conversation handoff.
//!
//! Never mounts or modifies the host `~/.gemini/antigravity-cli` directory
//! inside a Mutator chat sandbox. Instead, this module verifies the active
//! conversation under `ANTIGRAVITY_APP_DATA_DIR`, waits for the fork command's
//! tool result in `transcript.jsonl`, and stages a transactionally consistent
//! SQLite snapshot of `conversations/<id>.db` plus optional `annotations` and
//! `brain/<id>` files into the new chat's private `mutator-provider-state`.

use super::{
    model::{AgentModel, Backend},
    provider_state::{
        private_provider_state, read_regular, valid_gemini_session_id,
        GEMINI_TERMINAL_FORK_ANNOTATIONS, GEMINI_TERMINAL_FORK_BRAIN, GEMINI_TERMINAL_FORK_DB,
        GEMINI_TERMINAL_FORK_DIRECTORY, GEMINI_TERMINAL_FORK_SESSION,
    },
};
use anyhow::{ensure, Context, Result};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub const ANTIGRAVITY_CONVERSATION_ENV: &str = "ANTIGRAVITY_CONVERSATION_ID";
pub const ANTIGRAVITY_APP_DATA_ENV: &str = "ANTIGRAVITY_APP_DATA_DIR";

const MAX_TRANSCRIPT_BYTES: u64 = 256 * 1024 * 1024;
const MAX_ANNOTATIONS_BYTES: u64 = 16 * 1024 * 1024;
const MAX_BRAIN_BYTES: u64 = 128 * 1024 * 1024;
const MAX_BRAIN_FILES: usize = 8192;
const MAX_BRAIN_DEPTH: usize = 16;

pub fn validate_session(session: &str) -> Result<()> {
    ensure!(
        valid_gemini_session_id(session),
        "Antigravity CLI did not name a valid conversation identity"
    );
    Ok(())
}

pub fn active_app_data_dir() -> Result<PathBuf> {
    let raw = match std::env::var_os(ANTIGRAVITY_APP_DATA_ENV).filter(|value| !value.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => {
            if let Some(gemini_dir) =
                std::env::var_os("ANTIGRAVITY_GEMINI_DIR").filter(|value| !value.is_empty())
            {
                PathBuf::from(gemini_dir).join("antigravity-cli")
            } else {
                PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?)
                    .join(".gemini/antigravity-cli")
            }
        }
    };
    ensure!(
        raw.is_absolute(),
        "{ANTIGRAVITY_APP_DATA_ENV} must be an absolute path"
    );
    let canonical = raw.canonicalize().with_context(|| {
        format!(
            "open the active Antigravity data directory {}",
            raw.display()
        )
    })?;
    let _pinned = crate::open_owned_real_directory(&canonical, "Antigravity data directory")?;
    Ok(canonical)
}

pub fn discover(app_data_dir: &Path, session: &str) -> Result<(PathBuf, AgentModel)> {
    validate_session(session)?;
    let pinned_root = crate::open_owned_real_directory(app_data_dir, "Antigravity data directory")?;
    let conversations = crate::open_owned_real_directory(
        &crate::pinned_directory_path(&pinned_root).join("conversations"),
        "Antigravity conversations directory",
    )
    .context("find the active Antigravity conversations directory")?;
    let db_path = crate::pinned_directory_path(&conversations).join(format!("{session}.db"));
    verify_owned_regular_file(
        &db_path,
        seeddesk_workflow::sqlite_backup::MAX_SQLITE_BACKUP_BYTES,
        "Antigravity conversation database",
    )?;

    let transcript_path = app_data_dir
        .join("brain")
        .join(session)
        .join(".system_generated/logs/transcript.jsonl");
    let transcript = read_regular(&transcript_path, MAX_TRANSCRIPT_BYTES)?.with_context(|| {
        format!(
            "found no Antigravity transcript at {} to verify this conversation's model",
            transcript_path.display()
        )
    })?;
    let model = gemini_conversation_model(&transcript)?;
    Ok((transcript_path, model))
}

/// The model a recorded `agy` conversation's latest planner response ran on.
pub fn gemini_conversation_model(transcript: &[u8]) -> Result<AgentModel> {
    let recorded = transcript
        .split(|byte| *byte == b'\n')
        .rev()
        .find_map(|line| {
            let record: serde_json::Value = serde_json::from_slice(line).ok()?;
            if record.get("type")?.as_str()? != "PLANNER_RESPONSE" {
                return None;
            }
            let model = record.get("model")?.as_str()?.trim();
            (!model.is_empty()).then(|| model.to_owned())
        })
        .context(
            "this Antigravity conversation has no answer yet that says which model it runs on",
        )?;
    // Accept any effort variant of a registered Gemini family so terminal agy defaults fork into
    // Mutator.
    let matches_model = |model: &AgentModel| {
        if model.backend() != Some(Backend::Gemini) {
            return false;
        }
        if model.id() == recorded {
            return true;
        }
        let family = model
            .id()
            .strip_suffix("-xhigh")
            .or_else(|| model.id().strip_suffix("-high"))
            .or_else(|| model.id().strip_suffix("-medium"))
            .or_else(|| model.id().strip_suffix("-low"));
        family.is_some_and(|prefix| {
            recorded == prefix
                || matches!(
                    recorded.strip_prefix(prefix),
                    Some("-low" | "-medium" | "-high" | "-xhigh" | "-max")
                )
        })
    };
    AgentModel::ALL
        .into_iter()
        .find(matches_model)
        .with_context(|| {
            format!(
                "this Antigravity conversation runs on {recorded}, which no Mutator chat runs on, \
                 and a forked chat keeps its model"
            )
        })
}

pub fn records_fork_result(line: &[u8], identity: &str) -> bool {
    let marker = format!("SeedDesk Mutator fork: {identity}");
    if !line
        .windows(marker.len())
        .any(|window| window == marker.as_bytes())
    {
        return false;
    }
    let Ok(record) = serde_json::from_slice::<serde_json::Value>(line) else {
        return false;
    };
    if record.get("type").and_then(serde_json::Value::as_str) == Some("PLANNER_RESPONSE") {
        return false;
    }
    if record
        .get("status")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|status| status != "DONE" && status != "CORTEX_STEP_STATUS_DONE")
    {
        return false;
    }
    record
        .get("content")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|content| content.contains(&marker))
}

/// Stage a transactionally consistent snapshot of the terminal `agy`
/// conversation into the new chat's private `mutator-provider-state`.
pub fn stage(
    common_git_directory: &Path,
    identity: &str,
    model: AgentModel,
    app_data_dir: &Path,
    session: &str,
) -> Result<()> {
    ensure!(
        model.backend() == Some(Backend::Gemini),
        "only a Gemini conversation can be forked into a Gemini chat"
    );
    validate_session(session)?;
    let pinned_source =
        crate::open_owned_real_directory(app_data_dir, "Antigravity data directory")?;
    let conversations = crate::open_owned_real_directory(
        &crate::pinned_directory_path(&pinned_source).join("conversations"),
        "Antigravity conversations directory",
    )?;
    let source_db = crate::pinned_directory_path(&conversations).join(format!("{session}.db"));
    verify_owned_regular_file(
        &source_db,
        seeddesk_workflow::sqlite_backup::MAX_SQLITE_BACKUP_BYTES,
        "Antigravity conversation database",
    )?;

    let root = private_provider_state(common_git_directory, identity, model)?;
    let staged = crate::create_or_verify_real_subdirectory(
        &root,
        Path::new(GEMINI_TERMINAL_FORK_DIRECTORY),
        "staged Gemini terminal fork",
    )?;

    seeddesk_workflow::sqlite_backup::backup_sqlite_database(
        &source_db,
        &staged.join(GEMINI_TERMINAL_FORK_DB),
    )
    .context("snapshot the Antigravity conversation database")?;

    let annotations_dir = crate::pinned_directory_path(&pinned_source).join("annotations");
    if annotations_dir.is_dir() {
        if let Ok(pinned_annotations) =
            crate::open_owned_real_directory(&annotations_dir, "Antigravity annotations directory")
        {
            let source_annotations =
                crate::pinned_directory_path(&pinned_annotations).join(format!("{session}.pbtxt"));
            if let Some(bytes) = read_regular(&source_annotations, MAX_ANNOTATIONS_BYTES)? {
                let mut replacement = seeddesk_atomic_file::Replacing::create_exact(
                    staged.join(GEMINI_TERMINAL_FORK_ANNOTATIONS),
                )?;
                replacement.write_all(&bytes)?;
                replacement.commit()?;
            }
        }
    }

    let brain_root = crate::pinned_directory_path(&pinned_source).join("brain");
    if brain_root.is_dir() {
        if let Ok(pinned_brains) =
            crate::open_owned_real_directory(&brain_root, "Antigravity brain root")
        {
            let source_brain = crate::pinned_directory_path(&pinned_brains).join(session);
            if source_brain.is_dir() {
                if let Ok(pinned_brain) =
                    crate::open_owned_real_directory(&source_brain, "Antigravity brain directory")
                {
                    let destination_brain = crate::create_or_verify_real_subdirectory(
                        &staged,
                        Path::new(GEMINI_TERMINAL_FORK_BRAIN),
                        "staged Gemini brain directory",
                    )?;
                    let mut budget = BrainCopyBudget::default();
                    copy_owned_tree(&pinned_brain, &destination_brain, 0, &mut budget)?;
                }
            }
        }
    }

    // Write the session marker LAST: a half-staged fork never looks complete.
    let mut marker =
        seeddesk_atomic_file::Replacing::create_exact(staged.join(GEMINI_TERMINAL_FORK_SESSION))?;
    marker.write_all(session.as_bytes())?;
    marker.commit()?;
    Ok(())
}

#[derive(Default)]
struct BrainCopyBudget {
    files: usize,
    bytes: u64,
}

fn copy_owned_tree(
    source: &fs::File,
    destination: &Path,
    depth: usize,
    budget: &mut BrainCopyBudget,
) -> Result<()> {
    if depth >= MAX_BRAIN_DEPTH {
        return Ok(());
    }
    let euid = unsafe { libc::geteuid() };
    for entry in fs::read_dir(crate::pinned_directory_path(source))? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str == "." || name_str == ".." {
            continue;
        }
        let child_source = crate::pinned_directory_path(source).join(&name);
        let Ok(metadata) = fs::symlink_metadata(&child_source) else {
            continue;
        };
        if metadata.file_type().is_symlink() || metadata.uid() != euid {
            continue;
        }
        let child_destination = destination.join(&name);
        if metadata.is_dir() {
            if let Ok(pinned_child) =
                crate::open_owned_real_directory(&child_source, "Antigravity brain subdirectory")
            {
                let mut builder = fs::DirBuilder::new();
                builder.mode(0o700);
                match builder.create(&child_destination) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error.into()),
                }
                copy_owned_tree(&pinned_child, &child_destination, depth + 1, budget)?;
            }
        } else if metadata.is_file() && metadata.nlink() == 1 {
            if budget.files >= MAX_BRAIN_FILES
                || budget.bytes.saturating_add(metadata.len()) > MAX_BRAIN_BYTES
            {
                continue;
            }
            let Ok(file) = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
                .open(&child_source)
            else {
                continue;
            };
            let Ok(opened) = file.metadata() else {
                continue;
            };
            if !opened.is_file() || opened.uid() != euid || opened.nlink() != 1 {
                continue;
            }
            let remaining = MAX_BRAIN_BYTES.saturating_sub(budget.bytes);
            if opened.len() > remaining {
                continue;
            }
            let mut bytes = Vec::new();
            file.take(remaining + 1).read_to_end(&mut bytes)?;
            if bytes.len() as u64 > remaining {
                continue;
            }
            budget.files += 1;
            budget.bytes = budget.bytes.saturating_add(bytes.len() as u64);
            let mut replacement =
                seeddesk_atomic_file::Replacing::create_exact(&child_destination)?;
            replacement.write_all(&bytes)?;
            replacement.commit()?;
            let _ = fs::set_permissions(&child_destination, fs::Permissions::from_mode(0o600));
        }
    }
    Ok(())
}

fn verify_owned_regular_file(path: &Path, maximum: u64, label: &str) -> Result<()> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("open {label} {}", path.display()))?;
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect {label} {}", path.display()))?;
    ensure!(
        metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() } && metadata.nlink() == 1,
        "{label} {} must be an owned regular file",
        path.display()
    );
    ensure!(
        metadata.len() <= maximum,
        "{label} {} exceeds the {} byte handoff limit",
        path.display(),
        maximum
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_conversation_model_picks_latest_planner_response() {
        let transcript = concat!(
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","model":"gemini-4-neon-xhigh"}"#,
            "\n",
            r#"{"step_index":2,"type":"GENERIC","status":"DONE","content":"ok"}"#,
            "\n"
        );
        assert_eq!(
            gemini_conversation_model(transcript.as_bytes()).unwrap(),
            AgentModel::GeminiNeon
        );
    }

    #[test]
    fn gemini_conversation_model_refuses_unsupported_model() {
        let transcript = r#"{"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","model":"gemini-unknown"}"#;
        let error = gemini_conversation_model(transcript.as_bytes()).unwrap_err();
        assert!(error.to_string().contains("gemini-unknown"), "{error:#}");
    }

    #[test]
    fn gemini_conversation_model_accepts_effort_variants_of_registered_family() {
        for variant in [
            "gemini-4-neon",
            "gemini-4-neon-low",
            "gemini-4-neon-medium",
            "gemini-4-neon-high",
            "gemini-4-neon-xhigh",
            "gemini-4-neon-max",
        ] {
            let transcript = format!(
                r#"{{"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","model":"{variant}"}}"#
            );
            assert_eq!(
                gemini_conversation_model(transcript.as_bytes()).unwrap(),
                AgentModel::GeminiNeon,
                "{variant}"
            );
        }
        let other = r#"{"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","model":"gemini-3-pro-high"}"#;
        assert!(gemini_conversation_model(other.as_bytes()).is_err());
    }

    #[test]
    fn records_fork_result_matches_completed_generic_output_only() {
        let identity = "0123456789abcdef0123456789abcdef";
        let done = format!(
            r#"{{"type":"GENERIC","status":"DONE","content":"{identity}\nSeedDesk Mutator fork: {identity}\n"}}"#
        );
        assert!(records_fork_result(done.as_bytes(), identity));

        let running = format!(
            r#"{{"type":"GENERIC","status":"RUNNING","content":"SeedDesk Mutator fork: {identity}"}}"#
        );
        assert!(!records_fork_result(running.as_bytes(), identity));

        let planner = format!(
            r#"{{"type":"PLANNER_RESPONSE","status":"DONE","content":"SeedDesk Mutator fork: {identity}"}}"#
        );
        assert!(!records_fork_result(planner.as_bytes(), identity));
    }
}
