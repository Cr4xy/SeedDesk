//! The removable-media VM case's way into this crate's real file operations.
//!
//! Only a real FAT32 mount shows what its kernel driver does to them: a name
//! is found whatever its case, a permission change is refused, times keep
//! two-second steps and every new folder shows the mount's permissions, which
//! a document save's stage and an archive's workspace must accept. Mounting one needs privileges no headless test has, so
//! that VM case stages this crate's test executable in its guest
//! (`tests/vm/vm_acceptance/file_ops_probe.py`) and runs this one ignored test
//! there, once per operation, on its own files and its own USB stick. It
//! calls exactly the functions File Explorer's worker calls, and for `save`
//! the replacement Notepad's Save publishes through, and prints what they
//! returned as one line the case judges.

use serde_json::{json, Value};
use std::path::PathBuf;

/// The environment variable that names the operation and its paths.
const REQUEST: &str = "SEEDDESK_FILE_OPS_PROBE";
/// What begins the one result line, among the lines libtest prints itself.
const RESULT: &str = "seeddesk-file-ops-probe ";

#[test]
#[ignore = "test-owned entry the removable-media VM case runs on a real FAT32 USB stick"]
fn run_one_file_operation() {
    let request: Value = serde_json::from_str(
        &std::env::var(REQUEST).expect("the VM case names one file operation"),
    )
    .expect("the file operation request is JSON");
    // libtest has already begun its own line naming this test.
    println!("\n{RESULT}{}", answer(&request));
}

/// What one operation returned: `{"ok": …}` with its result, or
/// `{"error": …}` with the words File Explorer would show.
fn answer(request: &Value) -> Value {
    let path = |key: &str| {
        PathBuf::from(
            request[key]
                .as_str()
                .unwrap_or_else(|| panic!("the request has no {key}")),
        )
    };
    let result = match request["operation"].as_str() {
        Some("copy") => crate::files::copy_detailed(
            &path("source"),
            &path("into"),
            &mut |_| true,
            &mut crate::files::CopyPlans::default(),
        )
        .map(|finished| {
            json!({
                "destination": finished.destination,
                "metadata_kept": finished.metadata_kept,
            })
        })
        .map_err(|error| error.text),
        Some("move") => {
            crate::cross_volume::move_observed(&path("source"), &path("into"), None, &mut |_| true)
                .map(|moved| {
                    json!({
                        "destination": moved.destination,
                        "trashed": moved.original_in_trash.map(|item| item.entry.path),
                        "warning": moved.warning.map(|warning| warning.text),
                        "metadata_kept": moved.metadata_kept,
                    })
                })
                .map_err(|error| error.text)
        }
        Some("rename") => crate::files::rename(
            &path("path"),
            request["name"].as_str().expect("the request has a name"),
        )
        .map(|destination| json!({ "destination": destination })),
        Some("save") => save(
            &path("path"),
            request["text"].as_str().expect("the request has a text"),
        )
        .map(|bytes| json!({ "bytes": bytes }))
        .map_err(|error| error.to_string()),
        Some("compress") => crate::archive::create(
            &[path("source")],
            &path("archive"),
            &mut crate::ignore_progress,
        )
        .map(|archive| json!({ "archive": archive })),
        Some("extract") => crate::archive::extract(
            &path("archive"),
            &path("destination"),
            None,
            &mut crate::ignore_progress,
        )
        .map(|extraction| match extraction {
            crate::archive::Extraction::Done(destination) => json!({ "destination": destination }),
            crate::archive::Extraction::Skipped => json!({ "skipped": true }),
            crate::archive::Extraction::PasswordNeeded => json!({ "password_needed": true }),
        }),
        other => panic!("no file operation is called {other:?}"),
    };
    match result {
        Ok(value) => json!({ "ok": value }),
        Err(error) => json!({ "error": error }),
    }
}

/// Write `text` to `path` as Notepad's Save does: through a held stage that
/// replaces an existing file, or takes a free name, in one step.
fn save(path: &std::path::Path, text: &str) -> std::io::Result<u64> {
    use std::io::Write;
    let mut stage = seeddesk_atomic_file::PinnedReplacing::create_exact(path)?;
    let replacing = stage.original_file().is_some();
    stage.write_all(text.as_bytes())?;
    let receipt = if replacing {
        stage.commit_synced()?
    } else {
        stage.commit_new_synced()?
    };
    Ok(receipt.metadata.len())
}

/// The answers the VM case reads, on this machine's own filesystem: a copy
/// that keeps everything, a rename, and a refusal in words.
#[test]
fn answers_say_what_each_operation_returned() {
    let scratch = crate::test_scratch_directory("vm-probe", "answers");
    let (from, into) = (scratch.join("from"), scratch.join("into"));
    std::fs::create_dir(&from).expect("a source folder");
    std::fs::create_dir(&into).expect("a destination folder");
    seeddesk_atomic_file::write(from.join("note"), b"copied").expect("a source file");
    seeddesk_atomic_file::write(into.join("taken"), b"other").expect("an occupied name");

    let copied = answer(&json!({"operation": "copy", "source": from.join("note"), "into": into}));
    assert_eq!(
        copied,
        json!({"ok": {"destination": into.join("note"), "metadata_kept": true}})
    );
    assert_eq!(
        std::fs::read(into.join("note")).expect("the copy"),
        b"copied"
    );

    let renamed =
        answer(&json!({"operation": "rename", "path": into.join("note"), "name": "Note"}));
    assert_eq!(renamed, json!({"ok": {"destination": into.join("Note")}}));

    let refused =
        answer(&json!({"operation": "rename", "path": into.join("Note"), "name": "taken"}));
    assert_eq!(
        refused,
        json!({"error": "Something here is already called taken."})
    );

    for text in ["saved\n", "saved again\n"] {
        let saved =
            answer(&json!({"operation": "save", "path": into.join("saved.txt"), "text": text}));
        assert_eq!(saved, json!({"ok": {"bytes": text.len()}}));
        assert_eq!(
            std::fs::read_to_string(into.join("saved.txt")).expect("the saved text"),
            text
        );
    }

    let archive = scratch.join("packed.zip");
    let compressed = answer(&json!({"operation": "compress", "source": into, "archive": archive}));
    assert_eq!(compressed, json!({"ok": {"archive": archive}}));
    let unpacked = scratch.join("unpacked");
    let extracted =
        answer(&json!({"operation": "extract", "archive": archive, "destination": unpacked}));
    assert_eq!(extracted, json!({"ok": {"destination": unpacked}}));
    assert_eq!(
        std::fs::read_to_string(unpacked.join("saved.txt")).expect("the extracted text"),
        "saved again\n"
    );
    crate::remove_test_scratch(&scratch);
}
