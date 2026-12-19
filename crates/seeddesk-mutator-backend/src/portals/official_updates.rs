//! Official source updates use the same declared launch mode as dependency
//! checks, with their own report, source identity and pinned scripted turn.

use super::*;
pub use seeddesk_ui::network_activity::OFFICIAL_UPSTREAM;
use seeddesk_ui::network_activity::{
    is_official_commit, OfficialUpdateDocument, MAX_OFFICIAL_NOTICE_BYTES, OFFICIAL_NOTICE_PATH,
};

const SCANNER: &str = include_str!("../../../../scripts/official_updates.py");

/// This version's scanner, run as the canonical checkout's own file would be.
fn scanner(root: &Path) -> Result<Command> {
    let program = format!(
        "import sys\n__file__ = sys.argv.pop(1)\nexec(compile({}, __file__, 'exec'))",
        serde_json::to_string(SCANNER)?
    );
    let mut command = Command::new("/usr/bin/python3");
    command
        .args(["-I", "-c", &program])
        .arg(root.join("scripts/official_updates.py"));
    Ok(command)
}

pub(super) fn scan(root: &Path, home: &Path, force: bool) -> Result<()> {
    let mut command = scanner(root)?;
    command
        .arg("--root")
        .arg(root)
        .arg("--notification")
        .arg(home.join(OFFICIAL_NOTICE_PATH))
        .stdin(Stdio::null());
    let request = seeddesk_ui::network_activity::official_check_request(home);
    let requested_inode = force
        .then(|| {
            fs::symlink_metadata(&request)
                .ok()
                .map(|metadata| metadata.ino())
        })
        .flatten();
    if force {
        command.arg("--force");
    }
    let status = command
        .status()
        .context("start the official update check")?;
    if let Some(inode) = requested_inode {
        if fs::symlink_metadata(&request).is_ok_and(|metadata| metadata.ino() == inode) {
            fs::remove_file(&request).context("finish the explicit official update check")?;
        }
    }
    ensure!(
        status.success(),
        "the official update check exited with {status}"
    );
    Ok(())
}

pub(super) fn prepare(root: &Path, home: &Path, value: &str) -> Result<bool> {
    let bytes = read_bounded_owned_file(
        &home.join(OFFICIAL_NOTICE_PATH),
        MAX_OFFICIAL_NOTICE_BYTES,
        "official update report",
    )?;
    // The chat's program ends with the gate. A computer that cannot run it
    // is told so now, before a worktree, a build or a chat exists.
    let machine = scanner(root)?
        .args(["machine", "--root"])
        .arg(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .output()
        .context("check whether this computer can run SeedDesk's checks")?;
    ensure!(
        machine.status.success(),
        "{}",
        String::from_utf8_lossy(&machine.stderr).trim()
    );
    prepare_from_notice(root, &bytes, value)
}

pub fn prepare_from_notice(root: &Path, bytes: &[u8], value: &str) -> Result<bool> {
    let (key, open_window) = value
        .strip_prefix("prepare:")
        .map_or((value, true), |key| (key, false));
    let commit = key
        .strip_prefix("official:")
        .context("invalid official update request")?;
    ensure!(
        is_official_commit(commit),
        "the official update names no exact commit"
    );
    let document: OfficialUpdateDocument = serde_json::from_slice(bytes)?;
    ensure!(
        document.schema == 1 && document.root == root && document.upstream == OFFICIAL_UPSTREAM,
        "The official update report belongs to a different checkout. Check again in Settings → Network activity."
    );
    let notice = document
        .notice
        .context("This checkout already includes the advertised official updates.")?;
    ensure!(
        !notice.fast_forward,
        "This checkout has no changes of its own: run make update in it from a terminal to take the official update."
    );
    if let Some(refusal) = &notice.refusal {
        bail!("Merging the official update with your changes needs SeedDesk's checks, which this computer cannot run: {refusal}");
    }
    ensure!(
        notice.key == commit && document.upstream_oid.as_deref() == Some(commit),
        "The official updates changed. Reopen the warnings panel and try again."
    );
    ensure!(
        notice.opening == sanitize_prepared_message(&notice.opening),
        "The official update task could not be read. Check again in Settings → Network activity."
    );
    validate_prepare_chat_opening(&notice.opening)?;
    dependency_updates::prepare_upgrade_chat(
        root,
        notice.opening,
        FirstTurn {
            program: ScriptedTurnProgram::OfficialUpdate,
            upstream_commit: Some(commit.to_owned()),
        },
        open_window,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_official_warning_prepares_a_dormant_chat_pinned_to_its_exact_commit() {
        for prefix in ["", "prepare:"] {
            let (_temporary, root) = crate::tests_prelude::test_repository();
            let commit = "a".repeat(40);
            let bytes = serde_json::to_vec(&json!({
                "schema": 1, "root": root, "upstream": OFFICIAL_UPSTREAM,
                "upstream_oid": commit, "notice": {"key": commit,
                    "title": "Official updates", "detail": "Review the changes.",
                    "opening": "Merge the exact official update, keeping both histories."}
            }))
            .unwrap();
            assert_eq!(
                prepare_from_notice(&root, &bytes, &format!("{prefix}official:{commit}")).unwrap(),
                prefix.is_empty()
            );
            let store = ChatStore::open(&root).unwrap();
            let chats = store.scan_chat_logs().unwrap();
            assert_eq!(chats.len(), 1);
            let identity = &chats[0].0;
            let record = store.read_chat_scripted_turn(identity).unwrap().unwrap();
            assert_eq!(record.program, ScriptedTurnProgram::OfficialUpdate);
            assert_eq!(record.upstream_commit.as_deref(), Some(commit.as_str()));
            assert!(!store.owner_path(identity).exists());
            assert!(
                !crate::open_chat_log(&store.log_path(identity))
                    .unwrap()
                    .unwrap()
                    .has_agent_input_ever
            );
            assert!(
                prepare_from_notice(&root, &bytes, &format!("official:{}", "b".repeat(40)))
                    .is_err()
            );
            assert!(prepare_from_notice(
                Path::new("/another"),
                &bytes,
                &format!("official:{commit}")
            )
            .is_err());
        }
    }

    /// Neither a checkout that takes the update with `make update` nor a
    /// computer that cannot run the checks gets a chat; the refusal says why.
    #[test]
    fn fast_forward_and_refused_offers_prepare_no_chat() {
        let (_temporary, root) = crate::tests_prelude::test_repository();
        let commit = "a".repeat(40);
        for (extra, expected) in [
            (json!({"fast_forward": true}), "run make update"),
            (
                json!({"refusal": "/dev/kvm cannot be opened (No such file or directory)"}),
                "this computer cannot run: /dev/kvm cannot be opened",
            ),
        ] {
            let mut notice = json!({"key": commit, "title": "Official updates",
                "detail": "Review the changes.", "opening": "Merge the exact official update."});
            notice
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let bytes = serde_json::to_vec(&json!({
                "schema": 1, "root": root, "upstream": OFFICIAL_UPSTREAM,
                "upstream_oid": commit, "notice": notice
            }))
            .unwrap();
            let error = prepare_from_notice(&root, &bytes, &format!("official:{commit}"))
                .unwrap_err()
                .to_string();
            assert!(error.contains(expected), "{error}");
            let store = ChatStore::open(&root).unwrap();
            assert!(store.scan_chat_logs().unwrap().is_empty());
        }
    }
}
