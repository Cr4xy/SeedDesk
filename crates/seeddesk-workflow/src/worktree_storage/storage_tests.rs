use super::{
    artifacts::CHAT_GROWTH_TARGET_BYTES,
    completion::ChatDone,
    peaks::{self, ChatPeaks, StoragePhase},
    placement,
};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub(super) const CHAT: &str = "0123456789abcdef0123456789abcdef";
pub(super) const OTHER: &str = "fedcba9876543210fedcba9876543210";

pub(super) fn put(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(path, bytes).unwrap();
}

pub(super) fn provider_state_root(common: &Path, identity: &str) -> PathBuf {
    common
        .join("seeddesk/mutator-provider-state")
        .join(identity)
}

#[track_caller]
pub(super) fn err_text<T: std::fmt::Debug>(result: anyhow::Result<T>) -> String {
    format!("{:#}", result.unwrap_err())
}

#[track_caller]
pub(super) fn assert_err_contains<T: std::fmt::Debug>(
    result: anyhow::Result<T>,
    expected: &[&str],
) -> String {
    let error = err_text(result);
    for needle in expected {
        assert!(error.contains(needle), "missing {needle:?}: {error}");
    }
    error
}

pub(super) fn with_mode<T>(path: &Path, mode: u32, restore: u32, action: impl FnOnce() -> T) -> T {
    struct Restore<'a>(&'a Path, u32);
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            let result = fs::set_permissions(self.0, fs::Permissions::from_mode(self.1));
            if !std::thread::panicking() {
                result.unwrap();
            }
        }
    }
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    let _guard = Restore(path, restore);
    action()
}

fn chat_store(common: &Path) -> PathBuf {
    let store = common
        .join("seeddesk")
        .join(crate::merge_manager_protocol::MUTATOR_CHAT_STORE_DIRECTORY);
    fs::create_dir_all(&store).unwrap();
    store
}

fn inode(path: &Path) -> u64 {
    fs::metadata(path).unwrap().ino()
}

fn read_peaks(path: &Path) -> ChatPeaks {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn the_burst_allowance_decays_linearly_and_a_done_mark_does_not_restart_its_age() {
    let temporary = tempfile::tempdir().unwrap();
    let common = temporary.path();
    let store = chat_store(common);
    seeddesk_atomic_file::write(
        store.join(format!("{CHAT}.jsonl")),
        format!("{{\"kind\":\"created\",\"uuid\":\"{CHAT}\",\"created_unix_ms\":10000}}\n"),
    )
    .unwrap();
    let start = 10000;
    let hour = placement::ALLOWANCE_LIFETIME_MS;
    for (age, expected) in [
        (0, CHAT_GROWTH_TARGET_BYTES),
        (hour / 2, CHAT_GROWTH_TARGET_BYTES / 2),
        (hour, 0),
        (hour * 10, 0),
    ] {
        assert_eq!(
            placement::growth_bytes_at(common, CHAT, start + age),
            expected
        );
    }
    assert_eq!(placement::allowance_at(start, 0), CHAT_GROWTH_TARGET_BYTES);
    let done = store.join(format!("{CHAT}.done-v1"));
    seeddesk_atomic_file::write(
        &done,
        serde_json::to_vec(&ChatDone::by_person(start)).unwrap(),
    )
    .unwrap();
    assert_eq!(
        placement::growth_bytes_at(common, CHAT, start + hour / 2),
        0
    );
    fs::remove_file(done).unwrap();
    assert_eq!(
        placement::growth_bytes_at(common, CHAT, start + hour / 2),
        CHAT_GROWTH_TARGET_BYTES / 2
    );
    assert_eq!(placement::growth_bytes_at(common, CHAT, start + hour), 0);
}

#[test]
fn a_low_space_home_cannot_outrank_a_healthy_secondary_even_with_large_forecasts() {
    use super::disk::placement_rank;
    let gib = 1024 * 1024 * 1024;
    assert!(
        placement_rank(556 * gib, -100 * i128::from(gib))
            > placement_rank(132 * gib, 132 * i128::from(gib))
    );
}

#[test]
fn birth_is_durable_and_reopening_a_workspace_does_not_renew_the_allowance() {
    let temporary = tempfile::tempdir().unwrap();
    let common = temporary.path().join("repo.git");
    let storage = temporary.path().join(".seeddesk-mutator-worktrees/repo");
    fs::create_dir_all(common.join("seeddesk")).unwrap();
    fs::create_dir_all(&storage).unwrap();
    super::initialize_mutator_worktree_storage_marker(&storage, &common).unwrap();
    let workspace = storage.join(format!("chat-1-{CHAT}"));
    placement::reserve(&common, CHAT, &workspace, None).unwrap();
    let birth = placement::path(&common, CHAT)
        .unwrap()
        .with_extension("birth-v1");
    let value: serde_json::Value = serde_json::from_slice(&fs::read(&birth).unwrap()).unwrap();
    let start = value["created_unix_ms"].as_u64().unwrap();
    let birth_inode = inode(&birth);
    placement::reserve(&common, CHAT, &workspace, None).unwrap();
    assert_eq!(inode(&birth), birth_inode);
    // A retry after birth publication but before placement publication keeps
    // the same age too; no interrupted creation can renew it.
    fs::remove_file(placement::path(&common, CHAT).unwrap()).unwrap();
    placement::reserve(&common, CHAT, &workspace, None).unwrap();
    assert_eq!(inode(&birth), birth_inode);
    assert_eq!(
        placement::growth_bytes_at(&common, CHAT, start),
        CHAT_GROWTH_TARGET_BYTES
    );
    assert_eq!(
        placement::growth_bytes_at(&common, CHAT, start + placement::ALLOWANCE_LIFETIME_MS),
        0
    );
    placement::retire(&common, CHAT).unwrap();
    assert!(!birth.exists());
}

#[test]
fn hollow_and_filled_done_marks_release_growth_and_lowering_restores_it() {
    let temporary = tempfile::tempdir().unwrap();
    let common = temporary.path();
    let path = chat_store(common).join(format!("{CHAT}.done-v1"));
    assert_eq!(
        placement::growth_bytes(common, CHAT),
        CHAT_GROWTH_TARGET_BYTES
    );
    let hollow = ChatDone::by_agent(1, false, &"a".repeat(40));
    for done in [&hollow, &hollow.with_work_landed(), &ChatDone::by_person(2)] {
        seeddesk_atomic_file::write(&path, serde_json::to_vec(done).unwrap()).unwrap();
        assert_eq!(placement::growth_bytes(common, CHAT), 0);
        fs::remove_file(&path).unwrap();
        assert_eq!(
            placement::growth_bytes(common, CHAT),
            CHAT_GROWTH_TARGET_BYTES
        );
    }
    seeddesk_atomic_file::write(&path, b"invalid").unwrap();
    assert_eq!(
        placement::growth_bytes(common, CHAT),
        CHAT_GROWTH_TARGET_BYTES
    );
}

#[test]
fn sampled_peaks_preserve_larger_observations_and_each_workload_without_rewriting_unchanged_scans()
{
    let temporary = tempfile::tempdir().unwrap();
    let common = temporary.path();
    fs::create_dir(common.join("seeddesk")).unwrap();
    let first = BTreeMap::from([(11, 40), (22, 60)]);
    let larger = BTreeMap::from([(11, 700), (22, 100)]);
    peaks::observe(common, CHAT, StoragePhase::Workspace, 100, &first, 1).unwrap();
    peaks::observe(common, CHAT, StoragePhase::BuildOutputs, 900, &larger, 2).unwrap();
    let path = common
        .join("seeddesk")
        .join(peaks::DIRECTORY)
        .join(format!("{CHAT}.json"));
    let original_inode = inode(&path);
    peaks::observe(common, CHAT, StoragePhase::BuildOutputs, 200, &first, 3).unwrap();
    assert_eq!(inode(&path), original_inode);
    let record = read_peaks(&path);
    assert_eq!(record.peak.allocated_bytes, 900);
    assert_eq!(record.peak.filesystem_allocated_bytes, larger);
    assert_eq!(record.phases[&StoragePhase::Workspace].allocated_bytes, 100);
    assert_eq!(
        record.phases[&StoragePhase::BuildOutputs].allocated_bytes,
        900
    );
    assert_eq!(record.first_observed_unix_ms, 1);
    assert_eq!(record.last_peak_update_unix_ms, 2);
    // A new workload keeps its own peak even below the overall high-water mark.
    peaks::observe(common, CHAT, StoragePhase::VmPayloads, 300, &first, 4).unwrap();
    let record = read_peaks(&path);
    assert_eq!(record.peak.allocated_bytes, 900);
    assert_eq!(
        record.phases[&StoragePhase::VmPayloads].allocated_bytes,
        300
    );
    super::artifacts::clear_chat_artifacts(common, CHAT).unwrap();
    assert!(
        path.exists(),
        "archive payload cleanup retains observed history"
    );
}
