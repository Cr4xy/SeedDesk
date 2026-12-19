//! Small, content-free summaries of observed allocation peaks. These survive
//! archive and deletion; unchanged scans cause no additional writes. A sampled
//! peak is not a guarantee that no larger transient allocation occurred.

use super::artifacts::{ensure_directory, validate_identity, validate_owned_path};
use anyhow::{ensure, Result};
use seeddesk_core::lock_diagnostics::{
    publish_lock_context, CrossProcessLockPurpose, HeldFlock, LockMode, LockProvenance,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

pub const DIRECTORY: &str = "mutator-storage-peaks";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StoragePhase {
    #[default]
    Workspace,
    BuildOutputs,
    VmPayloads,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Peak {
    pub allocated_bytes: u64,
    pub filesystem_allocated_bytes: BTreeMap<u64, u64>,
}

impl Peak {
    fn observe(&mut self, bytes: u64, filesystems: &BTreeMap<u64, u64>) {
        self.allocated_bytes = self.allocated_bytes.max(bytes);
        for (device, bytes) in filesystems {
            let peak = self.filesystem_allocated_bytes.entry(*device).or_default();
            *peak = (*peak).max(*bytes);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ChatPeaks {
    pub schema: u32,
    pub first_observed_unix_ms: u64,
    pub last_peak_update_unix_ms: u64,
    pub peak: Peak,
    pub phases: BTreeMap<StoragePhase, Peak>,
}

/// Serialize only summary updates, separately from workspace lifecycle locks.
/// A second window must not replace a larger peak with its smaller observation.
pub fn observe(
    common: &Path,
    identity: &str,
    phase: StoragePhase,
    bytes: u64,
    filesystems: &BTreeMap<u64, u64>,
    at_unix_ms: u64,
) -> Result<()> {
    validate_identity(identity)?;
    let directory = ensure_directory(&common.join("seeddesk").join(DIRECTORY))?;
    #[allow(clippy::disallowed_methods)]
    // host-open: a lock file opened read-write, which never waits on a pipe, and checked by its descriptor next
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(directory.join(format!("{identity}.lock")))?;
    let metadata = lock.metadata()?;
    ensure!(
        metadata.is_file() && metadata.nlink() == 1 && metadata.uid() == unsafe { libc::geteuid() },
        "invalid storage peak lock"
    );
    let purpose = CrossProcessLockPurpose::WorkspaceStorageMeasurement;
    let mut lock = lock;
    let claim = loop {
        match HeldFlock::acquire(lock, LockMode::Exclusive, false, purpose)? {
            Ok(claim) => break claim,
            Err((returned, _)) => lock = returned,
        }
    };
    publish_lock_context(
        claim.file(),
        purpose,
        LockMode::Exclusive,
        LockProvenance::ExclusiveAcquisition,
    )?;
    let path = directory.join(format!("{identity}.json"));
    let previous: Option<ChatPeaks> = if validate_owned_path(&path)? {
        #[allow(clippy::disallowed_methods)]
        // host-open: a peak record in the shared state, which every sandbox masks or sees read-only
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)?;
        ensure!(
            file.metadata()?.is_file() && file.metadata()?.len() <= 65536,
            "invalid storage peak summary"
        );
        let mut input = Vec::new();
        file.take(65537).read_to_end(&mut input)?;
        ensure!(input.len() <= 65536, "storage peak summary is too large");
        let record: ChatPeaks = serde_json::from_slice(&input)?;
        ensure!(record.schema == 1, "unsupported storage peak summary");
        Some(record)
    } else {
        None
    };
    let mut record = previous.clone().unwrap_or(ChatPeaks {
        schema: 1,
        first_observed_unix_ms: at_unix_ms,
        last_peak_update_unix_ms: at_unix_ms,
        peak: Peak::default(),
        phases: BTreeMap::new(),
    });
    record.peak.observe(bytes, filesystems);
    record
        .phases
        .entry(phase)
        .or_default()
        .observe(bytes, filesystems);
    if previous.as_ref() == Some(&record) {
        return Ok(());
    }
    record.last_peak_update_unix_ms = at_unix_ms;
    let mut publication = seeddesk_atomic_file::Replacing::create(path)?;
    publication
        .file()
        .set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    serde_json::to_writer(&mut publication, &record)?;
    publication.commit_synced_with_ancestors()?;
    #[allow(clippy::disallowed_methods)]
    // host-open: the peak records' folder in the shared state, which every sandbox masks or sees read-only
    File::open(directory)?.sync_all()?;
    Ok(())
}
