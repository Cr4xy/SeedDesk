use super::*;

fn fixture_source(head: char, content: char) -> Source {
    Source {
        checkout: Checkout {
            head: head.to_string().repeat(40),
            fingerprint: content.to_string().repeat(64),
            dirty: true,
        },
        repositories: Vec::new(),
    }
}

fn line(event: &str, phase: char, source: Option<Source>) -> String {
    format!(
        "SEEDDESK_FOCUSED_SOURCE {}\n",
        serde_json::json!({
            "schema": 1, "event": event, "phase": phase.to_string().repeat(32), "command": "check", "source": source,
        })
    )
}

#[test]
fn changed_and_mixed_sources_survive_split_streams_noise_and_duplicate_remote_receipts() {
    let mut output = crate::gate::BuildOutput::default();
    let request = request_line(&Some(fixture_source('a', 'a')));
    for chunk in request.as_bytes().chunks(7) {
        output.retain(0, chunk);
    }
    let first = line("start", 'a', Some(fixture_source('b', 'b')));
    for chunk in first.as_bytes().chunks(11) {
        output.retain(1, chunk);
        output.retain(0, b"ordinary stdout\n");
    }
    output.retain(
        1,
        line("end", 'a', Some(fixture_source('b', 'b'))).as_bytes(),
    );
    output.retain(1, first.as_bytes());
    let report = output.source_receipts.report();
    assert_eq!(report["source_changed"], true);
    assert_eq!(report["mixed_source"], false);
    assert_eq!(report["phases"].as_array().unwrap().len(), 2);
    output.retain(
        0,
        line("start", 'b', Some(fixture_source('b', 'c'))).as_bytes(),
    );
    output.retain(
        0,
        line("end", 'b', Some(fixture_source('b', 'd'))).as_bytes(),
    );
    output.retain(0, "ordinary output\n".repeat(10_000).as_bytes());
    let report = output.source_receipts.report();
    assert_eq!(report["mixed_source"], true);
    assert_eq!(report["unavailable"], false);
    assert_eq!(report["incomplete"], false);
    assert!(output
        .source_receipts
        .summary()
        .contains("mixed_source=true"));
    assert!(
        !String::from_utf8_lossy(&output.tail.iter().copied().collect::<Vec<_>>())
            .contains("SEEDDESK_FOCUSED_SOURCE")
    );
}

#[test]
fn unknown_incomplete_and_truncated_receipts_never_claim_exact_source() {
    let mut receipts = Receipts::default();
    receipts.retain(b" SEEDDESK_FOCUSED_SOURCE {}");
    assert_eq!(receipts.report()["unavailable"], true);
    receipts.retain(request_line(&None).trim_end().as_bytes());
    receipts.retain(line("start", 'a', None).trim_end().as_bytes());
    assert_eq!(receipts.report()["unavailable"], true);
    assert_eq!(receipts.report()["incomplete"], true);
    for number in 0..40 {
        let record = serde_json::json!({ "schema": 1, "event": "start", "phase": format!("{number:032x}"),
            "command": "test", "source": fixture_source('b', 'b') });
        receipts.retain(format!("SEEDDESK_FOCUSED_SOURCE {record}").as_bytes());
    }
    assert_eq!(receipts.report()["truncated"], true);
    assert!(serde_json::to_vec(&receipts.report()).unwrap().len() < 20 * 1024);
}

/// `scripts/focused_source.py`'s reading of the same checkout.
fn python_checkout(root: &Path) -> Checkout {
    let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts");
    let output = std::process::Command::new("/usr/bin/python3")
        .args(["-B", "-c", "import sys,json; sys.path.insert(0,sys.argv[1]); import focused_source; print(json.dumps(focused_source.checkout(sys.argv[2])))"])
        .arg(scripts).arg(root).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn write(root: &Path, name: &str, content: impl AsRef<[u8]>) {
    seeddesk_atomic_file::write(root.join(name), content.as_ref()).unwrap();
}

/// Both readers name the same source in every state a checkout can be in, change no index, and
/// give a dirty checkout the fingerprint of a commit of the same content.
#[test]
fn both_readers_agree_on_every_state_and_on_a_commit_of_it() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    type Change = fn(&Path);
    let states: [(&str, Change); 13] = [
        ("clean", |_| {}),
        ("modified", |root| write(root, "input\n.rs", "revision B")),
        ("staged", |root| {
            write(root, "kept", "staged");
            git(root, &["add", "kept"]).unwrap();
        }),
        ("staged and changed again", |root| {
            write(root, "kept", "staged");
            git(root, &["add", "kept"]).unwrap();
            write(root, "kept", "changed again");
        }),
        ("untracked", |root| {
            fs::create_dir(root.join("new folder")).unwrap();
            write(root, "new folder/\u{fc}ntracked", "additional");
        }),
        ("deleted", |root| {
            fs::remove_file(root.join("kept")).unwrap();
        }),
        ("deleted in the index alone", |root| {
            git(root, &["rm", "-q", "--cached", "kept"]).unwrap();
        }),
        ("renamed", |root| {
            git(root, &["mv", "kept", "moved"]).unwrap();
        }),
        ("replaced by a folder", |root| {
            fs::remove_file(root.join("kept")).unwrap();
            fs::create_dir(root.join("kept")).unwrap();
            write(root, "kept/inside", "in the folder");
        }),
        ("executable", |root| {
            fs::set_permissions(root.join("kept"), fs::Permissions::from_mode(0o755)).unwrap();
        }),
        ("new symlink", |root| {
            symlink("input\n.rs", root.join("another")).unwrap();
        }),
        ("changed symlink", |root| {
            fs::remove_file(root.join("link")).unwrap();
            symlink("elsewhere", root.join("link")).unwrap();
        }),
        // Every way the padding of a hash's last block can fall.
        ("sizes", |root| {
            for size in [0, 1, 46, 47, 48, 55, 56, 63, 64, 65, 128, 200_000] {
                write(root, &format!("size-{size}"), vec![b'x'; size]);
            }
        }),
    ];
    let mut seen = std::collections::BTreeMap::new();
    for (state, change) in states {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        symlink("kept", root.join("link")).unwrap();
        crate::test_git::commit_files(
            root,
            &[
                (".gitignore", "ignored\n"),
                ("input\n.rs", "revision A"),
                ("kept", "kept"),
            ],
        );
        write(root, "ignored", "never counted");
        change(root);
        let index = fs::read(root.join(".git/index")).unwrap();
        let actual = checkout(&Reader::Clone, root).unwrap();
        assert_eq!(python_checkout(root), actual, "{state}");
        assert_eq!(fs::read(root.join(".git/index")).unwrap(), index, "{state}");
        assert_eq!(actual.dirty, state != "clean");
        if let Some(other) = seen.insert(actual.fingerprint.clone(), state) {
            // Git's index is no part of what a command compiles.
            assert_eq!((other, state), ("clean", "deleted in the index alone"));
        }

        if actual.dirty {
            git(root, &["add", "--all"]).unwrap();
            // Empty where only the index differed.
            crate::test_git::commit_empty(root, "snapshot");
        }
        let snapshot = checkout(&Reader::Clone, root).unwrap();
        assert!(!snapshot.dirty, "{state}");
        assert_eq!(snapshot.fingerprint, actual.fingerprint, "{state}");
        assert_eq!(python_checkout(root), snapshot, "{state}");
    }
}

#[test]
fn a_chats_own_worktree_is_read_alike() {
    let (_temporary, repository) = crate::tests_prelude::test_repository();
    let workspace = crate::ChatWorkspace::create(&repository, 1773).unwrap();
    let own = workspace.chat_git().unwrap();
    let clean = checkout(&Reader::Chat(&own), &workspace.path).unwrap();
    assert_eq!(python_checkout(&workspace.path), clean);
    assert!(!clean.dirty);
    write(&workspace.path, "untracked", "additional input");
    let dirty = checkout(&Reader::Chat(&own), &workspace.path).unwrap();
    assert_eq!(python_checkout(&workspace.path), dirty);
    assert!(dirty.dirty);
    assert_ne!(dirty.fingerprint, clean.fingerprint);
}

#[test]
fn an_entry_that_is_no_file_makes_the_source_unavailable() {
    let root = tempfile::tempdir().unwrap();
    crate::test_git::commit_files(root.path(), &[("input.rs", "revision A")]);
    fs::remove_file(root.path().join("input.rs")).unwrap();
    let _socket = std::os::unix::net::UnixListener::bind(root.path().join("input.rs")).unwrap();
    assert!(checkout(&Reader::Clone, root.path()).is_err());
}
