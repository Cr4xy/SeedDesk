use super::*;

/// What `scripts/rust_toolchain.py scan` writes for the desktop's Rust row,
/// and the record of what Rust's release server last said.
const NOTICE_PATH: &str = ".local/state/seeddesk/rust-toolchain-upgrade.json";
const RECORD_PATH: &str = ".local/state/seeddesk/rust-stable-release.json";
const MAX_NOTICE_BYTES: u64 = 64 * 1024;
const SCANNER: &str = include_str!("../../../../scripts/rust_toolchain.py");

#[derive(Deserialize)]
struct Document {
    schema: u32,
    root: PathBuf,
    #[serde(deserialize_with = "Option::deserialize")]
    notice: Option<Notice>,
}

#[derive(Deserialize)]
struct Notice {
    key: String,
    opening: String,
}

/// Prepares a dormant Rust upgrade chat (scripted first turn, starts nothing) from
/// prepare:<release> (existing window) or <release> (new window).
/// Returns whether the desktop requested a new Mutator window.
pub fn run_rust_toolchain_upgrade(value: &str) -> Result<bool> {
    ensure!(
        !prepare_chat_cli_is_inside_chat(
            std::env::var_os(PREPARE_CHAT_SOCKET_ENV).as_deref(),
            std::env::var_os("SEEDDESK_MUTATOR_CHAT_ID").as_deref(),
        ),
        "{}",
        prepare_chat_cli_sandbox_refusal()
    );
    let directory = std::env::current_dir().context("read the Mutator working directory")?;
    let (root, _) = canonical_repository_for_working_directory(&directory)?;
    let home = std::env::var_os("HOME").context("the desktop did not supply a home directory")?;
    let bytes = read_notice(Path::new(&home))?;
    prepare_rust_toolchain_upgrade_chat(&root, &bytes, value)
}

fn prepare_rust_toolchain_upgrade_chat(root: &Path, bytes: &[u8], value: &str) -> Result<bool> {
    let (release, open_window) = value
        .strip_prefix("prepare:")
        .map_or((value, true), |release| (release, false));
    ensure!(
        is_exact_release(release),
        "invalid Rust release in the warning"
    );
    let opening = opening_from_notice(bytes, root, release)?;
    let store = ChatStore::open(root)?;
    let identity = prepare_chat_with_scripted_first_turn(
        root,
        &store,
        super::dependency_updates::upgrade_chat_agent(root)?,
        opening,
        Some(ScriptedTurnProgram::RustToolchainUpgrade.into()),
    )?;
    // The person pressed the warning to see this chat: the window the
    // desktop raises, or the one it is about to open, shows it at once.
    store.request_chat_selection(&identity);
    Ok(open_window)
}

/// `1.97.1`, the only form of release the pin and the notice name.
pub(super) fn is_exact_release(text: &str) -> bool {
    let parts = text.split('.').collect::<Vec<_>>();
    parts.len() == 3
        && parts.iter().all(|part| {
            !part.is_empty() && part.len() <= 9 && part.bytes().all(|byte| byte.is_ascii_digit())
        })
}

pub(super) fn opening_from_notice(bytes: &[u8], root: &Path, release: &str) -> Result<String> {
    let document: Document =
        serde_json::from_slice(bytes).context("read the Rust upgrade notice")?;
    ensure!(
        document.schema == 1 && document.root == root,
        "The Rust upgrade notice belongs to a different checkout. Wait for the next check."
    );
    let notice = document
        .notice
        .context("SeedDesk already builds with the newest Rust release.")?;
    ensure!(
        notice.key == release,
        "The newest Rust release changed. Reopen the warnings panel and try again."
    );
    ensure!(
        notice.opening == sanitize_prepared_message(&notice.opening),
        "The Rust upgrade task could not be read. Wait for the next check."
    );
    validate_prepare_chat_opening(&notice.opening)?;
    Ok(notice.opening)
}

pub(super) fn read_notice(home: &Path) -> Result<Vec<u8>> {
    read_bounded_owned_file(
        &home.join(NOTICE_PATH),
        MAX_NOTICE_BYTES,
        "Rust upgrade notice",
    )
}

/// Runs the embedded Rust scanner against root with __file__ pointed at the canonical checkout so
/// Try mode executes these exact bytes while resolving unchanged sibling helper modules.
fn scan_command(root: &Path, home: &Path) -> Result<Command> {
    let program = format!(
        "import sys\n__file__ = sys.argv.pop(1)\nexec(compile({}, __file__, 'exec'))",
        serde_json::to_string(SCANNER)?
    );
    let mut command = Command::new("/usr/bin/python3");
    command
        .args(["-I", "-c", &program])
        .arg(root.join("scripts/rust_toolchain.py"))
        .arg("scan")
        .arg("--root")
        .arg(root)
        .arg("--notification")
        .arg(home.join(NOTICE_PATH))
        .arg("--record")
        .arg(home.join(RECORD_PATH))
        .stdin(Stdio::null());
    Ok(command)
}

/// Updates the canonical checkout's Rust row for newer stable releases; piggybacks on the
/// dependency scan (no separate schedule) and queries the server at most every few hours.
pub fn scan_rust_toolchain(root: &Path, home: &Path) -> Result<()> {
    let status = scan_command(root, home)?
        .status()
        .context("start the Rust release check")?;
    ensure!(
        status.success(),
        "the Rust release check exited with {status}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice(root: &Path, release: &str, opening: &str) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "schema": 1, "root": root, "notice": {
                "key": release, "release": release, "pinned": "1.97.1",
                "title": format!("Rust {release} is out; SeedDesk builds with 1.97.1"),
                "detail": "Press to prepare a Mutator chat that moves SeedDesk to it.",
                "opening": opening,
            }
        }))
        .unwrap()
    }

    #[test]
    fn the_rust_warning_prepares_a_dormant_upgrade_chat_in_both_window_modes() {
        for open_window in [false, true] {
            let (_temporary, root) = crate::tests_prelude::test_repository();
            let opening = "Move SeedDesk to Rust 1.99.0. It builds with Rust 1.97.1.";
            let bytes = notice(&root, "1.99.0", opening);
            let request = if open_window {
                "1.99.0".to_owned()
            } else {
                "prepare:1.99.0".to_owned()
            };
            assert_eq!(
                prepare_rust_toolchain_upgrade_chat(&root, &bytes, &request).unwrap(),
                open_window
            );
            let reader = ChatStore::open(&root).unwrap();
            // Preparation has completed; inspect the complete store rather
            // than a discovery slice that may yield to its time budget.
            let chats = reader.scan_chat_logs().unwrap();
            assert_eq!(chats.len(), 1);
            let identity = &chats[0].0;
            let log = crate::open_chat_log(&reader.log_path(identity))
                .unwrap()
                .unwrap();
            assert_eq!(
                reader.read_chat_prepared(identity),
                vec![opening.to_owned()]
            );
            assert!(!log.has_agent_input_ever);
            assert!(!reader.owner_path(identity).exists());
            let scripted = reader
                .read_chat_scripted_turn(identity)
                .unwrap()
                .expect("the upgrade chat records its scripted first turn");
            assert_eq!(scripted.program, ScriptedTurnProgram::RustToolchainUpgrade);
            assert_eq!(
                scripted.base_oid,
                ChatWorkspace::canonical_base(&root).unwrap().1
            );
            assert_eq!(
                log.header.agent,
                crate::portals::dependency_updates::upgrade_chat_agent(&root).unwrap()
            );
            let peer = crate::tests_prelude::independently_reopened_chat_store(&reader);
            let noticed = peer.take_chat_changes();
            assert_eq!(
                peer.take_chat_selection_request(&noticed).as_deref(),
                Some(identity.as_str())
            );
        }
    }

    #[test]
    fn a_press_needs_the_notice_it_saw_for_this_checkout() {
        let bytes = notice(
            Path::new("/repo"),
            "1.99.0",
            "Move SeedDesk to Rust 1.99.0.",
        );
        assert!(opening_from_notice(&bytes, Path::new("/repo"), "1.99.0")
            .unwrap()
            .contains("Rust 1.99.0"));
        assert!(opening_from_notice(&bytes, Path::new("/another"), "1.99.0").is_err());
        assert!(opening_from_notice(&bytes, Path::new("/repo"), "1.100.0").is_err());
        let resolved = br#"{"schema":1,"root":"/repo","notice":null}"#;
        assert!(opening_from_notice(resolved, Path::new("/repo"), "1.99.0").is_err());
        for invalid in [
            "stable",
            "1.99",
            "1.99.0-beta",
            "prepare:",
            "1..0",
            "1.99.0.1",
        ] {
            assert!(!is_exact_release(invalid), "{invalid}");
        }
        assert!(is_exact_release("1.100.0"));
        let (_temporary, root) = crate::tests_prelude::test_repository();
        let bytes = notice(&root, "1.99.0", "Move SeedDesk to Rust 1.99.0.");
        assert!(prepare_rust_toolchain_upgrade_chat(&root, &bytes, "prepare:stable").is_err());
    }

    #[test]
    fn the_embedded_scanner_runs_with_the_checkouts_own_helpers() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let output = scan_command(&root, Path::new("/unused"))
            .unwrap()
            .arg("--help")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("--notification"));
    }
}
