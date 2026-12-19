//! `make sandbox-sweep`: every Test Job once, inside the exact build sandbox a
//! Mutator chat's authoritative gate runs in, kept going past every failure.
//!
//! A chat's gate runs in a sandbox this crate assembles, and a check that
//! passes on the host can still fail there. The canonical checkout's own
//! `make check` runs on the host, so it can never show such a failure. This
//! mode, run from a host terminal, builds the gate's sandbox with the same
//! code a chat's broker uses (`sandboxed_build_helper_command_inner` with the
//! authoritative gate's resources, KVM included) around a detached worktree
//! at one commit, and runs the Full Repository diagnostic in it with
//! `--keep-going` and `--vm-keep-going`. It reads no proof, so every job runs,
//! and records the proof of every job that passed (`--record-proofs`): its
//! verdicts come from the same sandbox and runners as a chat's gate. It
//! accepts nothing and leaves the records below
//! `<common>/seeddesk/sandbox-sweeps/<id>/`.

use crate::{
    checkout_git_stdout, is_chat_identity, remove_chat_agent_cache,
    shared_seeddesk_state_directory, wait_observed_child, worktree_storage_directory,
    BuildSandboxResources, ChatWorkspace,
};
use anyhow::{bail, ensure, Context, Result};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// The repository command-line mode `make sandbox-sweep` calls.
pub const SANDBOX_SWEEP_ARGUMENT: &str = "--seeddesk-mutator-sandbox-sweep";

const SWEEP_WORKTREE_PREFIX: &str = "seeddesk-sandbox-sweep";
/// Below the shared SeedDesk state directory: one directory per sweep.
const SWEEP_STATE_DIRECTORY: &str = "sandbox-sweeps";
/// Inside the worktree, where the keep-going run writes its summary.
const SWEEP_RECORDS: &str = ".artifacts/sandbox-sweep";
/// What a sweep keeps of its worktree: its summary, every job's log and the
/// VM layer's retained failure artifacts.
const KEPT_RECORDS: [&str; 3] = [
    SWEEP_RECORDS,
    ".artifacts/test-jobs/runs",
    "tests/vm/artifacts",
];

/// Variables only a Mutator chat's sandbox carries.
const CHAT_MARKERS: [&str; 2] = ["SEEDDESK_MUTATOR_WORKTREE", crate::BUILD_BROKER_ACTIVE_ENV];

pub fn run_sandbox_sweep_cli(arguments: &[String]) -> Result<i32> {
    refuse_inside_a_chat(|name| std::env::var_os(name).is_some())?;
    let revision = match arguments {
        [] => "HEAD",
        [revision] => revision.as_str(),
        _ => bail!("usage: {SANDBOX_SWEEP_ARGUMENT} [COMMIT]"),
    };
    let directory = std::env::current_dir().context("read the working directory")?;
    let (canonical_root, common) =
        crate::portals::canonical_repository_for_working_directory(&directory)?;
    let commit = crate::workspace::working_directory_revision_commit(&directory, revision)?;
    let base_branch = checkout_git_stdout(
        &canonical_root,
        &["symbolic-ref", "--short", "HEAD"],
        "read the canonical branch",
    )?
    .trim()
    .to_owned();
    let identity = uuid::Uuid::new_v4().simple().to_string();
    ensure!(is_chat_identity(&identity), "sweep identity is invalid");
    let state = shared_seeddesk_state_directory(&common)?
        .join(SWEEP_STATE_DIRECTORY)
        .join(&identity);
    fs::create_dir_all(&state).context("create the sweep's state directory")?;
    let worktree = worktree_storage_directory(&canonical_root)?
        .join(format!("{SWEEP_WORKTREE_PREFIX}-{}", &identity[..12]));
    println!(
        "Sweeping {commit} in the gate's sandbox; records go to {}.",
        state.display()
    );
    add_worktree(&canonical_root, &worktree, &commit)?;
    let status = sweep(
        canonical_root.clone(),
        common.clone(),
        &identity,
        &worktree,
        &base_branch,
        &commit,
        &state,
    );
    let kept = keep_records(&worktree, &state.join("records"));
    let retired = retire(&canonical_root, &common, &identity, &worktree, &state);
    let status = status?;
    kept?;
    retired?;
    println!(
        "Sweep finished with status {status}; the summary is in {}.",
        state.join("records").join(SWEEP_RECORDS).display()
    );
    Ok(status)
}

fn refuse_inside_a_chat(present: impl Fn(&str) -> bool) -> Result<()> {
    ensure!(
        !CHAT_MARKERS.iter().any(|name| present(name)),
        "make sandbox-sweep runs from a host terminal; a chat's own gate already runs in this sandbox"
    );
    Ok(())
}

fn add_worktree(canonical_root: &Path, worktree: &Path, commit: &str) -> Result<()> {
    ensure!(!worktree.exists(), "sweep worktree path already exists");
    let output = seeddesk_agent_git::own_repository_git(canonical_root)?
        .args(["worktree", "add", "--quiet", "--detach"])
        .arg(worktree)
        .arg(commit)
        .stdin(Stdio::null())
        .output()
        .context("create the sweep's worktree")?;
    ensure!(
        output.status.success(),
        "Git could not create {}: {}",
        worktree.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

fn sweep(
    canonical_root: PathBuf,
    common: PathBuf,
    identity: &str,
    worktree: &Path,
    base_branch: &str,
    commit: &str,
    state: &Path,
) -> Result<i32> {
    let mut workspace = ChatWorkspace::from_checkout(
        canonical_root,
        common,
        identity.to_owned(),
        worktree.to_path_buf(),
        format!("mutator/{identity}/sweep"),
        base_branch.to_owned(),
        commit.to_owned(),
    )?;
    // Like a flake-soak member, every private store lives below this sweep's
    // own directory, so retiring the sweep removes one tree.
    let private = state.join("private");
    fs::create_dir_all(&private).context("create the sweep's private state")?;
    workspace.private_state_directory = private.clone();
    workspace.build_proof_path = private.join("proof");
    workspace.vm_lab_path = private.join("lab");
    workspace.vm_baseline_path = private.join("baseline");
    let mut command = workspace.sandboxed_build_helper_command_inner(
        Path::new("/usr/bin/python3"),
        &[
            "-B",
            "scripts/test_job_gate.py",
            "run",
            "--root",
            ".",
            "--full-repository",
            "--keep-going",
            "--vm-keep-going",
            "--record-proofs",
            "--records-directory",
            SWEEP_RECORDS,
        ]
        .map(str::to_owned),
        0,
        BuildSandboxResources::AUTHORITATIVE_GATE,
        None,
        None,
    )?;
    command.process_group(0).stdin(Stdio::null());
    let mut child = command
        .spawn_supervised()
        .context("start the sandboxed sweep")?;
    let status = wait_observed_child(&mut child).context("wait for the sandboxed sweep")?;
    Ok(status.code().unwrap_or(128))
}

fn keep_records(worktree: &Path, records: &Path) -> Result<()> {
    for relative in KEPT_RECORDS {
        let source = worktree.join(relative);
        if !source.exists() {
            continue;
        }
        let destination = records.join(relative);
        fs::create_dir_all(
            destination
                .parent()
                .context("a kept record has no parent directory")?,
        )?;
        let status = Command::new("cp")
            .arg("-a")
            .arg(&source)
            .arg(&destination)
            .status()
            .context("copy the sweep's records")?;
        ensure!(status.success(), "could not copy {}", source.display());
    }
    Ok(())
}

fn retire(
    canonical_root: &Path,
    common: &Path,
    identity: &str,
    worktree: &Path,
    state: &Path,
) -> Result<()> {
    let leaf = worktree
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    ensure!(
        leaf.starts_with(&format!("{SWEEP_WORKTREE_PREFIX}-")),
        "refusing to remove a path that is not a sweep worktree"
    );
    let output = seeddesk_agent_git::own_repository_git(canonical_root)?
        .args(["worktree", "remove", "--force"])
        .arg(worktree)
        .stdin(Stdio::null())
        .output()
        .context("remove the sweep's worktree")?;
    ensure!(
        output.status.success(),
        "Git could not remove {}: {}",
        worktree.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    remove_chat_agent_cache(
        &shared_seeddesk_state_directory(common)?,
        identity,
        "sweep build cache",
    )?;
    fs::remove_dir_all(state.join("private")).context("retire the sweep's private state")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sweep_refuses_to_run_inside_a_chat() {
        assert!(refuse_inside_a_chat(|_| false).is_ok());
        for marker in CHAT_MARKERS {
            let error = refuse_inside_a_chat(|name| name == marker).unwrap_err();
            assert!(format!("{error:#}").contains("host terminal"));
        }
    }

    #[test]
    fn a_sweep_keeps_its_summary_job_logs_and_vm_artifacts() {
        let temporary = tempfile::tempdir().unwrap();
        let worktree = temporary.path().join("worktree");
        for relative in KEPT_RECORDS {
            fs::create_dir_all(worktree.join(relative)).unwrap();
            seeddesk_atomic_file::write(worktree.join(relative).join("kept"), relative).unwrap();
        }
        fs::create_dir_all(worktree.join("target")).unwrap();
        let records = temporary.path().join("records");
        keep_records(&worktree, &records).unwrap();
        for relative in KEPT_RECORDS {
            assert_eq!(
                fs::read_to_string(records.join(relative).join("kept")).unwrap(),
                relative
            );
        }
        assert!(!records.join("target").exists());
    }
}
