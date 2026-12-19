//! What a gate's launcher knows about the host the gate runs on: whether its
//! filesystems have room for the gate's own bookkeeping, and whether a gate
//! reported the host itself as unusable. Both are host conditions, never a
//! verdict on the candidate.

use std::{fs, io, os::unix::fs::MetadataExt, path::Path};

/// A gate's final host-condition verdict survives make's status-2 wrapper.
pub const HOST_UNUSABLE_PREFIX: &str = "SeedDesk host unusable: ";
pub const HOST_BOOKKEEPING_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Scan bounded stream chunks, including a marker split across reads. This
/// is evidence only for a non-successful attempt, never a way to accept one.
#[derive(Default)]
pub struct HostConditionOutput {
    pending: Vec<u8>,
    skip_line: bool,
    pub observed: bool,
    pub condition: Option<String>,
}

impl HostConditionOutput {
    pub fn observe(&mut self, bytes: &[u8]) {
        // Only an actual report at the start of a line counts. A failing
        // assertion can quote a fixture's report without exhausting this host.
        for &byte in bytes {
            if byte == b'\n' {
                self.keep_condition();
                self.pending.clear();
                self.skip_line = false;
            } else if !self.skip_line {
                self.pending.push(byte);
                let prefix = HOST_UNUSABLE_PREFIX.as_bytes();
                if self.pending.len() <= prefix.len() && !prefix.starts_with(&self.pending) {
                    self.pending.clear();
                    self.skip_line = true;
                } else if self.pending.len() == prefix.len() {
                    self.observed = true;
                } else if self.pending.len() == 2048 {
                    self.keep_condition();
                    self.pending.clear();
                    self.skip_line = true;
                }
            }
        }
    }

    fn keep_condition(&mut self) {
        if self.condition.is_none() && self.pending.starts_with(HOST_UNUSABLE_PREFIX.as_bytes()) {
            self.condition = Some(String::from_utf8_lossy(&self.pending).trim().to_owned());
        }
    }

    pub fn finish(&mut self) {
        self.keep_condition();
    }
}

/// Check broker-owned output filesystems before opening logs or retaining
/// proof. The workload checks its own additional needs.
pub fn check_host_storage(paths: &[&Path]) -> io::Result<()> {
    check_host_storage_with(paths, |path| {
        use std::{ffi::CString, os::unix::ffi::OsStrExt};
        let name = CString::new(path.as_os_str().as_bytes())?;
        let mut statistics = unsafe { std::mem::zeroed::<libc::statvfs>() };
        if unsafe { libc::statvfs(name.as_ptr(), &mut statistics) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(statistics.f_bavail.saturating_mul(statistics.f_frsize))
    })
}

/// Apply the ordinary storage policy to supplied filesystem observations.
/// Validation fixtures supply capacity here instead of depending on the
/// filesystem their temporary checkout happens to occupy.
pub fn check_host_storage_with(
    paths: &[&Path],
    mut available: impl FnMut(&Path) -> io::Result<u64>,
) -> io::Result<()> {
    let mut devices = std::collections::BTreeSet::new();
    for requested in paths {
        let mut path = *requested;
        while !path.exists() {
            path = path
                .parent()
                .ok_or_else(|| io::Error::other("no backing filesystem"))?;
        }
        if !devices.insert(fs::metadata(path)?.dev()) {
            continue;
        }
        let free = available(path)?;
        if free < HOST_BOOKKEEPING_BYTES {
            return Err(io::Error::new(io::ErrorKind::StorageFull, format!(
                "{HOST_UNUSABLE_PREFIX}disk space on the filesystem holding {}: {free} bytes free ({:.1} GiB), {HOST_BOOKKEEPING_BYTES} bytes needed (4 GiB) for proofs, gate logs and retained builds. Reclaim this worktree's stopped VM inputs with python3 -B scripts/host_storage.py clean-vm or its unused build outputs on that filesystem; keep diagnostic logs and other chats' files. Then run make check on the same clean commit. Jobs that already passed keep their proofs and do not run again.", path.display(), free as f64 / 1073741824.0)));
        }
    }
    Ok(())
}

pub fn is_storage_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<io::Error>().is_some_and(|error| {
            error.kind() == io::ErrorKind::StorageFull || error.raw_os_error() == Some(libc::EDQUOT)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broker_storage_refusal_names_capacity_without_creating_outputs() {
        let temporary = tempfile::tempdir().unwrap();
        let output = temporary.path().join("not-created/proof");
        let error = check_host_storage_with(&[&output], |_| Ok(1024)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        assert!(error.to_string().contains("1024 bytes free"));
        assert!(error.to_string().contains("4294967296 bytes needed"));
        assert!(!output.exists());
        let mut measurements = 0;
        check_host_storage_with(&[temporary.path(), &output], |_| {
            measurements += 1;
            Ok(HOST_BOOKKEEPING_BYTES)
        })
        .unwrap();
        assert_eq!(measurements, 1, "aliases share one filesystem allowance");
    }

    #[test]
    fn host_condition_report_survives_every_stream_split() {
        let line = format!("{HOST_UNUSABLE_PREFIX}disk space exhausted\n");
        for split in 0..line.len() {
            let mut output = HostConditionOutput::default();
            output.observe(&line.as_bytes()[..split]);
            output.observe(&line.as_bytes()[split..]);
            assert!(output.observed);
            assert!(output.pending.len() < 2048);
            assert_eq!(output.condition.as_deref(), Some(line.trim()));
        }
        let mut output = HostConditionOutput::default();
        output.observe(b"an ordinary candidate failure");
        assert!(!output.observed);
        output.observe(
            format!("\nAssertionError: fixture returned {HOST_UNUSABLE_PREFIX}full disk\n")
                .as_bytes(),
        );
        assert!(!output.observed);
        output.observe(format!("{HOST_UNUSABLE_PREFIX}the real host is full\n").as_bytes());
        assert!(output.observed);
    }

    #[test]
    fn host_condition_keeps_bounded_text_and_unterminated_verdicts() {
        let mut output = HostConditionOutput::default();
        output.observe(
            b"FAILED: tests-device could not run here: broken driver. Other jobs continue.\n",
        );
        assert!(!output.observed);
        let verdict = format!("{HOST_UNUSABLE_PREFIX}fixture driver is broken");
        output.observe(verdict.as_bytes());
        output.finish();
        assert_eq!(output.condition.as_deref(), Some(verdict.as_str()));

        let mut output = HostConditionOutput::default();
        output.observe(format!("{HOST_UNUSABLE_PREFIX}{}", "x".repeat(8192)).as_bytes());
        output.finish();
        assert!(output.observed);
        assert_eq!(output.condition.unwrap().len(), 2048);
        assert!(output.pending.is_empty());
    }
}
