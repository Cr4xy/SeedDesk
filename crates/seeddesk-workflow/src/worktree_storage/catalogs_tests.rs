use super::super::storage_tests::{provider_state_root, put, with_mode, CHAT, OTHER};
use super::*;
use std::os::unix::fs::{symlink, PermissionsExt};

fn catalog_root(common: &Path, identity: &str, model: &str) -> PathBuf {
    provider_state_root(common, identity)
        .join(model)
        .join("cache/remote_plugin_catalog")
}

#[test]
fn catalogs_without_any_checkout_or_artifact_are_discovered_and_only_exact_leaves_retire() {
    let temporary = tempfile::tempdir().unwrap();
    let common = temporary.path().join("common.git");
    let root = provider_state_root(&common, CHAT).join("model-a");
    let catalog = catalog_root(&common, CHAT, "model-a");
    let sentinels = [
        "sessions/2026/rollout.jsonl",
        "sessions/conversation.json",
        "archived_sessions/old.jsonl",
        "projects/project/session.jsonl",
        "archived_projects/project/session.jsonl",
        "state.sqlite",
        "state.sqlite-wal",
        "state.sqlite-shm",
        "logs_1.sqlite",
        "attachments/picture.png",
        "attachments/important.json",
        "goals/goal.json",
        "memories/history.md",
        "logs/operations.jsonl",
        "config.toml",
        "auth.json",
        "history.jsonl",
        "plugins/cache/package/payload.json",
        "plugins/installed_plugins.json",
        "cache/other/catalog.json",
        "cache/remote_plugin_catalog_backup/keep.json",
        "cache/remote_plugin_catalog/state.sqlite",
        "cache/remote_plugin_catalog/state.sqlite-wal",
        "cache/remote_plugin_catalog/state.sqlite-shm",
        "cache/remote_plugin_catalog/unknown.bin",
        "cache/remote_plugin_catalog/nested/keep.json",
    ];
    for (index, name) in sentinels.iter().enumerate() {
        put(
            &root.join(name),
            format!("sentinel {index}\0\u{ff}").as_bytes(),
        );
    }
    let transcript = common.join(format!("seeddesk/mutator-chats/{CHAT}.jsonl"));
    put(&transcript, b"precious Mutator transcript");
    let other = catalog_root(&common, OTHER, "model-a").join("full.json");
    put(&other, b"unrelated live chat");
    put(&catalog.join("snapshot.json"), b"not parsed as JSON");
    // An unreadable catalog is still disposable: only metadata is examined.
    fs::set_permissions(
        catalog.join("snapshot.json"),
        fs::Permissions::from_mode(0o000),
    )
    .unwrap();
    let second = catalog_root(&common, CHAT, "retired-model").join("old.json");
    put(&second, b"another snapshot");
    let outside = temporary.path().join("conversation.json");
    put(&outside, b"never follow a catalog link");
    symlink(&outside, catalog.join("link.json")).unwrap();
    fs::hard_link(&outside, catalog.join("hardlink.json")).unwrap();
    fs::create_dir(catalog.join("directory.json")).unwrap();

    assert!(super::super::artifacts::chat_artifacts_present(&common, CHAT).unwrap());
    super::super::artifacts::clear_chat_artifacts(&common, CHAT).unwrap();
    assert!(!super::super::artifacts::chat_artifacts_present(&common, CHAT).unwrap());
    assert_eq!(clear_remote_plugin_catalogs(&common, CHAT).unwrap(), 0);
    assert!(!catalog.join("snapshot.json").exists());
    assert!(!second.exists());
    for (index, name) in sentinels.iter().enumerate() {
        assert_eq!(
            fs::read(root.join(name)).unwrap(),
            format!("sentinel {index}\0\u{ff}").as_bytes(),
            "{name}"
        );
    }
    assert_eq!(
        fs::read(transcript).unwrap(),
        b"precious Mutator transcript"
    );
    assert_eq!(fs::read(other).unwrap(), b"unrelated live chat");
    assert_eq!(fs::read(&outside).unwrap(), b"never follow a catalog link");
    assert!(fs::symlink_metadata(catalog.join("link.json"))
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(catalog.join("directory.json").is_dir());
    assert!(catalog.join("hardlink.json").is_file());
}

#[test]
fn every_catalog_ancestor_refuses_symlink_redirection_and_keeps_native_state() {
    for component in [
        "common.git",
        "seeddesk",
        "mutator-provider-state",
        CHAT,
        "model",
        "cache",
        "remote_plugin_catalog",
    ] {
        let temporary = tempfile::tempdir().unwrap();
        let common = temporary.path().join("common.git");
        let target = catalog_root(&common, CHAT, "model").join("full.json");
        put(&target, b"retained snapshot");
        let path = target
            .ancestors()
            .find(|p| p.file_name().is_some_and(|s| s == component))
            .unwrap();
        let outside = temporary.path().join("outside");
        fs::rename(path, &outside).unwrap();
        symlink(&outside, path).unwrap();
        let result = clear_remote_plugin_catalogs(&common, CHAT);
        // A model symlink is an unknown entry, not a model to traverse.
        if component != "model" {
            assert!(result.is_err(), "{component}");
        }
        assert_eq!(fs::read(&target).unwrap(), b"retained snapshot");
    }
    let temporary = tempfile::tempdir().unwrap();
    assert!(clear_remote_plugin_catalogs(temporary.path(), "../elsewhere").is_err());
    assert!(clear_remote_plugin_catalogs(Path::new("relative"), CHAT).is_err());
}

#[test]
fn bounded_passes_and_a_failed_unlink_leave_discovery_for_retry() {
    let temporary = tempfile::tempdir().unwrap();
    let common = temporary.path().join("common.git");
    let catalog = catalog_root(&common, CHAT, "model");
    for index in 0..MAX_REMOVALS + 3 {
        put(&catalog.join(format!("{index}.json")), b"snapshot");
    }
    assert!(with_mode(&catalog, 0o500, 0o700, || {
        clear_remote_plugin_catalogs(&common, CHAT)
    })
    .is_err());
    assert!(remote_plugin_catalogs_present(&common, CHAT).unwrap());
    assert_eq!(
        clear_remote_plugin_catalogs(&common, CHAT).unwrap(),
        MAX_REMOVALS
    );
    assert!(remote_plugin_catalogs_present(&common, CHAT).unwrap());
    // A file that vanished between passes is harmless.
    let remaining = fs::read_dir(&catalog)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::remove_file(remaining).unwrap();
    assert_eq!(clear_remote_plugin_catalogs(&common, CHAT).unwrap(), 2);
    assert!(!remote_plugin_catalogs_present(&common, CHAT).unwrap());
    assert_eq!(clear_remote_plugin_catalogs(&common, CHAT).unwrap(), 0);
    assert!(catalog.is_dir());
}

#[test]
fn a_partial_failure_preserves_discovery_and_other_models_can_make_progress() {
    let temporary = tempfile::tempdir().unwrap();
    let common = temporary.path().join("common.git");
    let first = catalog_root(&common, CHAT, "first").join("full.json");
    let second = catalog_root(&common, CHAT, "second").join("full.json");
    put(&first, b"first snapshot");
    put(&second, b"second snapshot");
    assert!(with_mode(second.parent().unwrap(), 0o500, 0o700, || {
        clear_remote_plugin_catalogs(&common, CHAT)
    })
    .is_err());
    assert!(!first.exists());
    assert_eq!(fs::read(&second).unwrap(), b"second snapshot");
    assert!(remote_plugin_catalogs_present(&common, CHAT).unwrap());
    assert_eq!(clear_remote_plugin_catalogs(&common, CHAT).unwrap(), 1);
    assert!(!remote_plugin_catalogs_present(&common, CHAT).unwrap());
}

#[test]
fn replacing_a_catalog_parent_cannot_redirect_a_pinned_unlink_into_history() {
    let temporary = tempfile::tempdir().unwrap();
    let common = temporary.path().join("common.git");
    let catalog = catalog_root(&common, CHAT, "model");
    let saved_catalog = catalog.with_file_name("original-catalog");
    let history = temporary
        .path()
        .join("unrelated-conversations-and-attachments");
    put(&catalog.join("full.json"), b"disposable snapshot");
    put(
        &history.join("full.json"),
        b"precious transcript or JSON attachment",
    );
    visit(&common, CHAT, |candidate| {
        // Replace the pathname after inspection, exactly at the unlink boundary.
        // The candidate must still name the directory the cleaner pinned.
        fs::rename(&catalog, &saved_catalog)?;
        symlink(&history, &catalog)?;
        assert_eq!(fs::read(candidate)?, b"disposable snapshot");
        fs::remove_file(candidate)?;
        Ok(true)
    })
    .unwrap();
    assert!(!saved_catalog.join("full.json").exists());
    assert_eq!(
        fs::read(history.join("full.json")).unwrap(),
        b"precious transcript or JSON attachment"
    );
    assert!(clear_remote_plugin_catalogs(&common, CHAT).is_err());
    assert_eq!(
        fs::read(history.join("full.json")).unwrap(),
        b"precious transcript or JSON attachment"
    );
}
