//! What the shared provisioned-image builders published, for a waiting gate.
//!
//! A gate that needs a VM layer and finds no sealed image waits behind one
//! builder that every other checkout on this host is also waiting for. Its
//! serial log and package-store log live in whichever worktree happens to be
//! building, so from inside this chat "downloads are advancing", "the origin
//! is refusing every request" and "the builder died an hour ago" all look
//! the same: a lock wait. Each builder therefore publishes a bounded record
//! into the shared cache directory, and `inspect_gate` reports the newest of
//! them beside this gate's own evidence.
//!
//! Nothing here is authority. A record is what a builder last said; it can
//! lag its builder, outlive it, or name a process whose successor now holds
//! the lock. The kernel lock remains the only exclusion, so every record is
//! reported with its age, its publisher's liveness, and that caveat.

use serde::Deserialize;
use serde_json::{json, Value};
use std::{ffi::OsStr, fs, io::Read, os::unix::fs::MetadataExt, path::Path};

/// The subdirectory `tests/vm/vm_acceptance/builder_status.py` publishes into.
pub const STATUS_DIRECTORY: &str = "builder-status";
const RECORD_SCHEMA: u32 = 1;
const MAX_RECORD_BYTES: u64 = 4096;
/// The current builder, whichever it replaced, and enough around them to see
/// a succession. Anything older answers nothing a waiting gate is asking.
const MAX_REPORTED_RECORDS: usize = 6;
/// A bound on the directory scan itself, independent of what is valid in it.
const MAX_SCANNED_ENTRIES: usize = 64;

/// Must match the Python publisher enum (checked by tests/vm/test_builder_status.py).
const PHASES: [&str; 6] = [
    "preparing",
    "booting_guest",
    "installing_packages",
    "sealing",
    "published",
    "failed",
];
const FAILURES: [&str; 5] = [
    "none",
    "guest_exited_early",
    "guest_reported_failure",
    "provisioning_timeout",
    "builder_error",
];
const TERMINAL_PHASES: [&str; 2] = ["published", "failed"];
const EVIDENCE_LIMITS: &str = "A builder publishes this for itself; it is not proof of current ownership. The kernel lock is the only exclusion, so a record can lag a live builder, outlive a dead one, or describe the builder a replacement has already superseded. Compare record_age_seconds, last_progress_age_seconds and publisher_process_live before concluding that a shared build is advancing or wedged. Absent counters mean nothing was observed, never zero work.";

#[derive(Deserialize)]
struct BuilderRecord {
    schema: u32,
    cache_key: String,
    phase: String,
    failure: String,
    started_unix_ms: u64,
    phase_since_unix_ms: u64,
    updated_unix_ms: u64,
    progress_unix_ms: Option<u64>,
    deadline_unix_ms: Option<u64>,
    store_observed: bool,
    resources_completed: u64,
    resources_total: Option<u64>,
    bytes_completed: u64,
    bytes_total: Option<u64>,
    origin_failures: u64,
    origin_attempts: u64,
    unavailable: Vec<String>,
    builder: Option<seeddesk_core::lock_diagnostics::LockAcquisitionContext>,
}

impl BuilderRecord {
    fn valid(&self) -> bool {
        self.schema == RECORD_SCHEMA
            && self.cache_key.len() == 64
            && self
                .cache_key
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            && PHASES.contains(&self.phase.as_str())
            && FAILURES.contains(&self.failure.as_str())
            && self.resources_total.is_none()
            && self.bytes_total.is_none()
            && self.unavailable.len() <= 8
            && self.unavailable.iter().all(|field| {
                // A record field name, not free text: the only thing this
                // list is for is naming which counters were not observed.
                !field.is_empty()
                    && field.len() <= 64
                    && field
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
            })
            && self
                .builder
                .as_ref()
                .is_none_or(|builder| builder.validate().is_ok())
    }
}

/// Returns null instead of clamping negative deltas to zero when the host clock steps backwards.
fn seconds_between(from: u64, to: u64) -> Value {
    match to.checked_sub(from) {
        Some(milliseconds) => json!(milliseconds / 1000),
        None => Value::Null,
    }
}

fn describe(record: &BuilderRecord, now_unix_ms: u64) -> Value {
    let publisher_live = record.builder.as_ref().map(|builder| {
        crate::vm_controller::process_start_ticks(builder.pid) == Some(builder.start_ticks)
    });
    let deadline = record
        .deadline_unix_ms
        .filter(|_| !TERMINAL_PHASES.contains(&record.phase.as_str()));
    json!({
        "cache_key": record.cache_key,
        "phase": record.phase,
        "failure": record.failure,
        "terminal": TERMINAL_PHASES.contains(&record.phase.as_str()),
        "record_age_seconds": seconds_between(record.updated_unix_ms, now_unix_ms),
        "phase_age_seconds": seconds_between(record.phase_since_unix_ms, now_unix_ms),
        "build_age_seconds": seconds_between(record.started_unix_ms, now_unix_ms),
        "last_progress_age_seconds": record
            .progress_unix_ms
            .map_or(Value::Null, |progress| seconds_between(progress, now_unix_ms)),
        "observed_any_progress": record.progress_unix_ms.is_some(),
        "deadline_in_seconds": deadline
            .map_or(Value::Null, |deadline| seconds_between(now_unix_ms, deadline)),
        "past_deadline": deadline.map(|deadline| now_unix_ms > deadline),
        "package_store_observed": record.store_observed,
        "resources_completed": record.store_observed.then_some(record.resources_completed),
        "resources_total": Value::Null,
        "bytes_completed": record.store_observed.then_some(record.bytes_completed),
        "bytes_total": Value::Null,
        "origin_failures": record.store_observed.then_some(record.origin_failures),
        "origin_attempts": record.store_observed.then_some(record.origin_attempts),
        "unavailable": record.unavailable,
        "acquisition_provenance": record
            .builder
            .as_ref()
            .map_or(Value::Null, |builder| json!(builder.describe())),
        "publisher_process_live": publisher_live,
    })
}

/// Read every valid record under one shared VM cache directory, newest first; absent, unreadable,
/// foreign, oversized, and malformed files are counted as discarded rather than reported or fatal.
pub fn report(cache: Option<&Path>, now_unix_ms: u64) -> Value {
    let Some(cache) = cache else {
        return json!({
            "available": false,
            "reason": "this chat host did not name a shared VM cache directory",
        });
    };
    let directory = cache.join(STATUS_DIRECTORY);
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return json!({
                "available": true,
                "builders": [],
                "discarded_records": 0,
                "truncated": false,
                "reason": "no shared VM image build has published a status record",
                "evidence_limits": EVIDENCE_LIMITS,
            })
        }
        Err(error) => {
            return json!({
                "available": false,
                "reason": format!("shared VM builder status is unreadable: {}", error.kind()),
            })
        }
    };
    let mut records = Vec::new();
    let mut discarded = 0;
    let mut truncated = false;
    for (scanned, entry) in entries.enumerate() {
        if scanned >= MAX_SCANNED_ENTRIES {
            truncated = true;
            break;
        }
        let Ok(entry) = entry else {
            discarded += 1;
            continue;
        };
        let name = entry.file_name();
        let Some(key) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
            continue;
        };
        if key.len() != 64
            || !key
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            continue;
        }
        match read_record(&directory, &name) {
            Some(record) if record.cache_key == key => records.push(record),
            _ => discarded += 1,
        }
    }
    records.sort_by_key(|record| std::cmp::Reverse(record.updated_unix_ms));
    if records.len() > MAX_REPORTED_RECORDS {
        records.truncate(MAX_REPORTED_RECORDS);
        truncated = true;
    }
    json!({
        "available": true,
        "builders": records
            .iter()
            .map(|record| describe(record, now_unix_ms))
            .collect::<Vec<_>>(),
        "discarded_records": discarded,
        "truncated": truncated,
        "evidence_limits": EVIDENCE_LIMITS,
    })
}

/// Build a gate's summary with the builder count and newest record, stripping provenance and
/// `unavailable` names (already implied by null counters); the processes view keeps full records.
pub fn summary(report: &Value) -> Value {
    let mut summary = report.clone();
    let Some(builders) = summary
        .as_object_mut()
        .and_then(|summary| summary.remove("builders"))
    else {
        return summary;
    };
    let builders = builders.as_array().cloned().unwrap_or_default();
    let mut newest = builders.first().cloned().unwrap_or(Value::Null);
    if let Some(newest) = newest.as_object_mut() {
        newest.remove("acquisition_provenance");
        newest.remove("unavailable");
    }
    summary["builders_reported"] = json!(builders.len());
    summary["newest_builder"] = newest;
    summary
}

fn read_record(directory: &Path, name: &OsStr) -> Option<BuilderRecord> {
    let (file, size) =
        seeddesk_core::beneath::open_regular_file(directory, Path::new(name)).ok()?;
    let metadata = file.metadata().ok()?;
    if metadata.uid() != unsafe { libc::geteuid() } || size > MAX_RECORD_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_RECORD_BYTES {
        return None;
    }
    let record: BuilderRecord = serde_json::from_slice(&bytes).ok()?;
    record.valid().then_some(record)
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_core::lock_diagnostics::{
        CrossProcessLockPurpose, LockAcquisitionContext, LockMode, LockProvenance,
    };
    use serde_json::json;

    const NOW: u64 = 1_800_000_000_000;

    fn context() -> LockAcquisitionContext {
        LockAcquisitionContext::capture(
            CrossProcessLockPurpose::VmCacheProvision,
            LockMode::Exclusive,
            LockProvenance::ExclusiveAcquisition,
        )
        .unwrap()
    }

    fn record(key: &str, updated: u64, phase: &str) -> Value {
        json!({
            "schema": 1, "cache_key": key, "phase": phase, "failure": "none",
            "started_unix_ms": updated - 60_000, "phase_since_unix_ms": updated - 10_000,
            "updated_unix_ms": updated, "progress_unix_ms": updated - 5_000,
            "deadline_unix_ms": updated + 3_600_000, "store_observed": true,
            "resources_completed": 412, "resources_total": Value::Null,
            "bytes_completed": 987_654_321_u64, "bytes_total": Value::Null,
            "origin_failures": 3, "origin_attempts": 9,
            "unavailable": ["resources_total", "bytes_total"],
            "builder": context(),
        })
    }

    fn publish(cache: &Path, key: &str, value: &Value) {
        let directory = cache.join(STATUS_DIRECTORY);
        fs::create_dir_all(&directory).unwrap();
        seeddesk_atomic_file::write(
            directory.join(format!("{key}.json")),
            serde_json::to_vec(value).unwrap(),
        )
        .unwrap();
    }

    /// A gate's summary keeps the newest builder's own record, without the
    /// provenance that makes six of them several kilobytes, and says how many
    /// published.
    #[test]
    fn a_summary_keeps_only_the_newest_builder_without_its_provenance() {
        let cache = tempfile::tempdir().unwrap();
        let older = "a".repeat(64);
        let newer = "b".repeat(64);
        publish(cache.path(), &older, &record(&older, NOW - 9_000, "failed"));
        publish(
            cache.path(),
            &newer,
            &record(&newer, NOW - 1_000, "installing_packages"),
        );
        let full = report(Some(cache.path()), NOW);
        assert!(full["builders"][0]["acquisition_provenance"].is_string());
        let summary = summary(&full);
        assert!(summary.get("builders").is_none());
        assert_eq!(summary["builders_reported"], 2);
        assert_eq!(summary["newest_builder"]["cache_key"], newer);
        assert_eq!(summary["newest_builder"]["publisher_process_live"], true);
        assert!(summary["newest_builder"]
            .get("acquisition_provenance")
            .is_none());
        assert!(summary["newest_builder"].get("unavailable").is_none());
        assert_eq!(summary["newest_builder"]["resources_total"], Value::Null);
        assert_eq!(summary["evidence_limits"], full["evidence_limits"]);
        let empty = summary_of_nothing();
        assert_eq!(empty["builders_reported"], 0);
        assert_eq!(empty["newest_builder"], Value::Null);
        let unnamed = report(None, NOW);
        assert_eq!(super::summary(&unnamed), unnamed);
    }

    fn summary_of_nothing() -> Value {
        let cache = tempfile::tempdir().unwrap();
        summary(&report(Some(cache.path()), NOW))
    }

    #[test]
    fn a_waiter_reads_progress_failure_and_the_deadline_it_is_measured_against() {
        let cache = tempfile::tempdir().unwrap();
        let key = "a".repeat(64);
        publish(
            cache.path(),
            &key,
            &record(&key, NOW - 4_000, "installing_packages"),
        );
        let reported = report(Some(cache.path()), NOW);
        assert_eq!(reported["available"], true);
        let builder = &reported["builders"][0];
        assert_eq!(builder["cache_key"], key);
        assert_eq!(builder["phase"], "installing_packages");
        assert_eq!(builder["terminal"], false);
        assert_eq!(builder["record_age_seconds"], 4);
        assert_eq!(builder["last_progress_age_seconds"], 9);
        assert_eq!(builder["resources_completed"], 412);
        assert_eq!(builder["origin_failures"], 3);
        assert_eq!(builder["origin_attempts"], 9);
        assert_eq!(builder["past_deadline"], false);
        assert_eq!(builder["deadline_in_seconds"], 3_596);
        assert_eq!(builder["publisher_process_live"], true);
        assert_eq!(reported["discarded_records"], 0);

        let mut failed = record(&key, NOW - 1_000, "failed");
        failed["failure"] = json!("provisioning_timeout");
        failed["deadline_unix_ms"] = json!(NOW - 600_000);
        publish(cache.path(), &key, &failed);
        let builder = report(Some(cache.path()), NOW)["builders"][0].clone();
        assert_eq!(builder["phase"], "failed");
        assert_eq!(builder["failure"], "provisioning_timeout");
        assert_eq!(builder["terminal"], true);
        // A finished build's deadline says nothing; only a running one can be
        // late, so the terminal record reports neither.
        assert_eq!(builder["deadline_in_seconds"], Value::Null);
        assert_eq!(builder["past_deadline"], Value::Null);
    }

    #[test]
    fn a_replacement_builder_is_reported_beside_the_one_it_superseded() {
        let cache = tempfile::tempdir().unwrap();
        let first = "b".repeat(64);
        let second = "c".repeat(64);
        let mut expired = record(&first, NOW - 3_600_000, "failed");
        expired["failure"] = json!("provisioning_timeout");
        publish(cache.path(), &first, &expired);
        publish(
            cache.path(),
            &second,
            &record(&second, NOW - 2_000, "installing_packages"),
        );
        let reported = report(Some(cache.path()), NOW);
        let builders = reported["builders"].as_array().unwrap();
        assert_eq!(builders.len(), 2);
        assert_eq!(builders[0]["cache_key"], second);
        assert_eq!(builders[0]["phase"], "installing_packages");
        assert_eq!(builders[1]["cache_key"], first);
        assert_eq!(builders[1]["failure"], "provisioning_timeout");
        assert_eq!(builders[1]["record_age_seconds"], 3_600);
    }

    /// Stale evidence must never read as a live holder. The record's age and
    /// its publisher's liveness both stay explicit, and the reply says in
    /// words that only the kernel lock decides ownership.
    #[test]
    fn a_stale_record_is_never_reported_as_current_ownership() {
        let cache = tempfile::tempdir().unwrap();
        let key = "d".repeat(64);
        let mut stale = record(&key, NOW - 7_200_000, "installing_packages");
        let mut dead = context();
        // A PID whose start ticks cannot match any live process: the record
        // outlived whatever published it.
        dead.pid = 1;
        dead.start_ticks = u64::MAX;
        stale["builder"] = json!(dead);
        stale["progress_unix_ms"] = Value::Null;
        publish(cache.path(), &key, &stale);
        let reported = report(Some(cache.path()), NOW);
        let builder = &reported["builders"][0];
        assert_eq!(builder["record_age_seconds"], 7_200);
        assert_eq!(builder["publisher_process_live"], false);
        assert_eq!(builder["observed_any_progress"], false);
        assert_eq!(builder["last_progress_age_seconds"], Value::Null);
        let limits = reported["evidence_limits"].as_str().unwrap();
        assert!(limits.contains("not proof of current ownership"));
        assert!(limits.contains("kernel lock"));
    }

    #[test]
    fn only_exact_valid_records_are_reported_and_the_rest_are_counted() {
        let cache = tempfile::tempdir().unwrap();
        let directory = cache.path().join(STATUS_DIRECTORY);
        fs::create_dir_all(&directory).unwrap();
        let key = "e".repeat(64);
        publish(cache.path(), &key, &record(&key, NOW, "sealing"));

        let mut wrong_schema = record(&"1".repeat(64), NOW, "sealing");
        wrong_schema["schema"] = json!(2);
        publish(cache.path(), &"1".repeat(64), &wrong_schema);
        let mut invented_phase = record(&"2".repeat(64), NOW, "sealing");
        invented_phase["phase"] = json!("downloading");
        publish(cache.path(), &"2".repeat(64), &invented_phase);
        let mut fabricated_total = record(&"3".repeat(64), NOW, "sealing");
        fabricated_total["resources_total"] = json!(500);
        publish(cache.path(), &"3".repeat(64), &fabricated_total);
        // A record naming an identity other than its own file cannot be used
        // to attribute one builder's progress to another image.
        publish(cache.path(), &"4".repeat(64), &record(&key, NOW, "sealing"));
        seeddesk_atomic_file::write(directory.join(format!("{}.json", "5".repeat(64))), "{")
            .unwrap();
        seeddesk_atomic_file::write(
            directory.join(format!("{}.json", "6".repeat(64))),
            vec![b'x'; (MAX_RECORD_BYTES + 1) as usize],
        )
        .unwrap();
        seeddesk_atomic_file::write(directory.join("notes.txt"), "ignored").unwrap();
        seeddesk_atomic_file::write(
            directory.join(format!(".{}.99.partial", "7".repeat(64))),
            "{}",
        )
        .unwrap();

        let reported = report(Some(cache.path()), NOW);
        let builders = reported["builders"].as_array().unwrap();
        assert_eq!(builders.len(), 1);
        assert_eq!(builders[0]["cache_key"], key);
        assert_eq!(reported["discarded_records"], 6);
        assert_eq!(reported["truncated"], false);
    }

    #[test]
    fn an_absent_directory_and_an_unnamed_cache_are_distinguished() {
        let cache = tempfile::tempdir().unwrap();
        let reported = report(Some(cache.path()), NOW);
        assert_eq!(reported["available"], true);
        assert!(reported["builders"].as_array().unwrap().is_empty());
        assert!(reported["reason"]
            .as_str()
            .unwrap()
            .contains("no shared VM image build"));
        let missing = report(None, NOW);
        assert_eq!(missing["available"], false);
        assert!(missing["reason"]
            .as_str()
            .unwrap()
            .contains("did not name a shared VM cache"));
    }

    /// A builder that has published nothing about its package store is not a
    /// builder that fetched nothing: absent counters must stay absent.
    #[test]
    fn unobserved_counters_are_absent_rather_than_zero() {
        let cache = tempfile::tempdir().unwrap();
        let key = "f".repeat(64);
        let mut early = record(&key, NOW, "booting_guest");
        early["store_observed"] = json!(false);
        early["resources_completed"] = json!(0);
        early["bytes_completed"] = json!(0);
        early["origin_failures"] = json!(0);
        early["origin_attempts"] = json!(0);
        publish(cache.path(), &key, &early);
        let builder = report(Some(cache.path()), NOW)["builders"][0].clone();
        assert_eq!(builder["package_store_observed"], false);
        assert_eq!(builder["resources_completed"], Value::Null);
        assert_eq!(builder["bytes_completed"], Value::Null);
        assert_eq!(builder["origin_failures"], Value::Null);
        assert_eq!(
            builder["unavailable"],
            json!(["resources_total", "bytes_total"])
        );
    }

    /// The host clock can step between a publication and this read. An
    /// interval that would run backwards is reported as unavailable rather
    /// than as a fresh record.
    #[test]
    fn a_record_from_the_future_reports_no_age_instead_of_zero() {
        let cache = tempfile::tempdir().unwrap();
        let key = "0".repeat(64);
        publish(cache.path(), &key, &record(&key, NOW + 30_000, "sealing"));
        let builder = report(Some(cache.path()), NOW)["builders"][0].clone();
        assert_eq!(builder["record_age_seconds"], Value::Null);
        assert_eq!(builder["last_progress_age_seconds"], Value::Null);
    }

    /// Cross-language integration test: decodes output from the real Python publisher in this repo
    /// because source-level vocabulary checks cannot catch field renames.
    #[test]
    fn the_real_python_publisher_writes_a_record_this_reader_decodes() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("the Mutator package sits two directories below the repository")
            .to_path_buf();
        assert!(
            root.join("tests/vm/vm_acceptance/builder_status.py")
                .is_file(),
            "the publisher this reader is paired with is missing from {}",
            root.display()
        );
        let cache = tempfile::tempdir().unwrap();
        let key = "9f".repeat(32);
        // Isolated, with the package named explicitly rather than through an
        // inherited environment: this decodes the repository's own publisher,
        // not whatever a `PYTHONPATH` happened to be pointing at.
        let published = std::process::Command::new("python3")
            .current_dir(&root)
            .args([
                "-I",
                "-c",
                r#"
import json, pathlib, sys
sys.path.insert(0, sys.argv[1])
from vm_acceptance import builder_status
cache = pathlib.Path(sys.argv[2])
log = cache / "package-store.log"
status = builder_status.BuilderStatus(sys.argv[3], store_log=log, cache=cache)
staged = cache / "package-store.log.partial"
staged.write_text(json.dumps({"event": "hit", "bytes": 4096, "path": "/pool/x"}) + chr(10))
staged.replace(log)
status.enter(builder_status.Phase.INSTALLING_PACKAGES, deadline_seconds=7200)
status.observe()
"#,
            ])
            .arg(root.join("tests/vm"))
            .arg(cache.path())
            .arg(&key)
            .output()
            .expect("run the shared builder status publisher");
        assert!(
            published.status.success(),
            "publisher failed: {}",
            String::from_utf8_lossy(&published.stderr)
        );
        let now = crate::now_unix_ms();
        let reported = report(Some(cache.path()), now);
        assert_eq!(reported["discarded_records"], 0);
        let builder = &reported["builders"][0];
        assert_eq!(builder["cache_key"], key);
        assert_eq!(builder["phase"], "installing_packages");
        assert_eq!(builder["failure"], "none");
        assert_eq!(builder["package_store_observed"], true);
        assert_eq!(builder["resources_completed"], 1);
        assert_eq!(builder["bytes_completed"], 4096);
        assert_eq!(builder["observed_any_progress"], true);
        assert_eq!(builder["past_deadline"], false);
        assert_eq!(
            builder["unavailable"],
            json!(["resources_total", "bytes_total"])
        );
        assert!(builder["acquisition_provenance"]
            .as_str()
            .unwrap()
            .contains("purpose=vm_cache_provision"));
        // The publishing interpreter has exited, which is exactly the state a
        // waiter must not read as a live holder.
        assert_eq!(builder["publisher_process_live"], false);
    }

    #[test]
    fn the_reported_builder_set_is_bounded() {
        let cache = tempfile::tempdir().unwrap();
        for index in 0..(MAX_REPORTED_RECORDS + 3) {
            let key = format!("{index:064x}");
            publish(
                cache.path(),
                &key,
                &record(&key, NOW - (index as u64) * 1_000, "installing_packages"),
            );
        }
        let reported = report(Some(cache.path()), NOW);
        let builders = reported["builders"].as_array().unwrap();
        assert_eq!(builders.len(), MAX_REPORTED_RECORDS);
        assert_eq!(builders[0]["cache_key"], format!("{:064x}", 0));
        assert_eq!(reported["truncated"], true);
    }
}
