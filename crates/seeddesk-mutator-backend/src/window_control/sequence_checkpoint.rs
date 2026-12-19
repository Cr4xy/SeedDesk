//! Fault-build-only admission checkpoint for exact window observation: fixture creates one private
//! allocation, a validated baseline claims it once and waits for matching release/cancel, and
//! expiry fails without releasing.

use super::*;
use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub nonce: String,
    pub session: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    schema: u8,
    nonce: String,
    session: String,
    epoch: u64,
    window: u64,
}

impl Request {
    pub fn validate(&self) -> Result<()> {
        for value in [&self.nonce, &self.session] {
            ensure!(
                value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit()),
                "Invalid window observation checkpoint identity."
            );
        }
        Ok(())
    }

    fn identity(
        &self,
        sequence: &WindowSequence,
        baseline: &WindowSessionStatus,
    ) -> Result<Identity> {
        self.validate()?;
        ensure!(
            baseline.session == self.session,
            "Window checkpoint belongs to another session."
        );
        ensure!(
            baseline.epoch == sequence.geometry.epoch,
            "Window checkpoint belongs to another grant."
        );
        Ok(Identity {
            schema: 1,
            nonce: self.nonce.clone(),
            session: self.session.clone(),
            epoch: baseline.epoch,
            window: sequence.window,
        })
    }
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() },
        "Invalid checkpoint record owner."
    );
    let mut bytes = Vec::new();
    file.take(4097).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 4096, "Oversized checkpoint record.");
    Ok(serde_json::from_slice(&bytes)?)
}

fn publish(path: &Path, value: &impl Serialize) -> Result<()> {
    let temporary = path.with_extension("writing");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    serde_json::to_writer(&mut file, value)?;
    file.write_all(b"\n")?;
    std::fs::rename(temporary, path)?;
    Ok(())
}

struct Admission {
    // Retain directory FD so replacement cannot move control authority.
    _directory: File,
    path: PathBuf,
    identity: Identity,
    outcome: &'static str,
}

impl Drop for Admission {
    fn drop(&mut self) {
        let _ = publish(
            &self.path.join("terminal.json"),
            &json!({
                "identity": self.identity, "outcome": self.outcome,
            }),
        );
    }
}

fn hold_at(directory: &Path, identity: Identity, deadline: Instant) -> Result<()> {
    let owned = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(directory)?;
    let metadata = owned.metadata()?;
    ensure!(
        metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o777 == 0o700,
        "Window checkpoint allocation is not private."
    );
    // descriptor-path: in-process this process reads and writes below the directory it holds open
    let path = PathBuf::from(format!("/proc/self/fd/{}", owned.as_raw_fd()));
    // create_new prevents a duplicate request from reusing this allocation,
    // even if the original caller has not read its terminal receipt yet.
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path.join("claimed"))?;
    let mut admission = Admission {
        _directory: owned,
        path,
        identity,
        outcome: "failed",
    };
    // Claim BEFORE reading the arm. Cleanup first removes arm.json, then
    // observes claimed: a late claim cannot enter the hold, while every
    // earlier claimant must publish its terminal receipt before removal.
    ensure!(
        read::<Identity>(&admission.path.join("arm.json"))? == admission.identity,
        "Window checkpoint arm names another request or grant."
    );
    let process =
        seeddesk_core::process_facts::reference(Path::new("/proc/self"), std::process::id())?
            .context("The checkpoint process has no live birth.")?;
    publish(
        &admission.path.join("admitted.json"),
        &json!({
            "identity": admission.identity, "process": process,
        }),
    )?;
    // The release is published into the checkpoint's own directory, which
    // announces it.
    let released = seeddesk_wait::Changes::of(&admission.path)?;
    loop {
        ensure!(
            !WINDOW_SEQUENCE.expired(deadline),
            "Window observation checkpoint reached its stall guard."
        );
        match read::<Value>(&admission.path.join("release.json")) {
            Ok(value) => {
                ensure!(
                    value.as_object().is_some_and(|fields| fields.len() == 2)
                        && value["identity"] == serde_json::to_value(&admission.identity)?,
                    "Window checkpoint release names another request or grant."
                );
                match value["action"].as_str() {
                    Some("release") => {
                        admission.outcome = "released";
                        return Ok(());
                    }
                    Some("cancel") => {
                        admission.outcome = "cancelled";
                        anyhow::bail!("Window observation checkpoint was cancelled.");
                    }
                    _ => anyhow::bail!("Invalid window checkpoint action."),
                }
            }
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) => {}
            Err(error) => return Err(error),
        }
        released.wait(&WINDOW_SEQUENCE.until(deadline))?;
    }
}

pub(super) fn after_baseline(
    sequence: &WindowSequence,
    baseline: &WindowSessionStatus,
    deadline: Instant,
) -> Result<()> {
    let Some(request) = &sequence.fault_checkpoint else {
        return Ok(());
    };
    let home = std::env::var_os("HOME").context("Window checkpoint has no private home.")?;
    let directory = PathBuf::from(home)
        .join(".local/state/seeddesk-window-checkpoints")
        .join(&request.nonce);
    hold_at(&directory, request.identity(sequence, baseline)?, deadline)
}

#[cfg(test)]
#[path = "sequence_checkpoint_tests.rs"]
mod tests;
