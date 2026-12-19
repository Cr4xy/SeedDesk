use super::*;
use seeddesk_asset_repositories::{holds::Binding, host_input};
use std::os::unix::process::CommandExt;

const NOTICE_PATH: &str = ".local/state/seeddesk/dependency-updates.json";
/// The host input naming the asset repositories the scan reads beside
/// SeedDesk, rewritten before every scan.
const SCAN_HOST_INPUT_PATH: &str = ".local/state/seeddesk/dependency-updates-repositories.json";
const MAX_NOTICE_BYTES: u64 = 256 * 1024;
const AUDITOR: &str = include_str!("../../../../scripts/dependency_updates.py");

#[derive(Deserialize)]
struct Document {
    schema: u32,
    root: PathBuf,
    #[serde(deserialize_with = "Option::deserialize")]
    notice: Option<Notice>,
    /// The security-fix notice: young releases that fix an advisory naming a
    /// version SeedDesk is on. It prepares no chat; only its key is read, to
    /// answer a press of its row with what to do instead.
    #[serde(default)]
    security: Option<SecurityNotice>,
    /// Whether the scan covered SeedDesk's own sources, which it does only in
    /// Maintainer Mode, or only the apps of the asset repositories. A notice
    /// written before scans said covered SeedDesk.
    #[serde(default = "covered_seeddesk_by_default")]
    seeddesk: bool,
}

const fn covered_seeddesk_by_default() -> bool {
    true
}

#[derive(Deserialize)]
struct Notice {
    key: String,
    opening: String,
}

#[derive(Deserialize)]
struct SecurityNotice {
    key: String,
}

/// What a press of the security-fix notice's row, from a desktop that still
/// offered one, is told: the notice prepares nothing.
const SECURITY_NOTICE_REFUSAL: &str = "The security-fix notice approves nothing and prepares no \
     chat. To adopt a release it names, start a chat and say which release to adopt.";

/// Broker-owned generation-declared mode: scans never allocate a chat and preparation never starts
/// a provider.
/// Returns whether the desktop requested a new Mutator window.
pub fn run_dependency_updates(value: &str) -> Result<bool> {
    ensure!(
        !prepare_chat_cli_is_inside_chat(
            std::env::var_os(PREPARE_CHAT_SOCKET_ENV).as_deref(),
            std::env::var_os("SEEDDESK_MUTATOR_CHAT_ID").as_deref(),
        ),
        "{}",
        prepare_chat_cli_sandbox_refusal()
    );
    let directory = std::env::current_dir().context("read the Mutator working directory")?;
    let (root, common) = canonical_repository_for_working_directory(&directory)?;
    let home = std::env::var_os("HOME").context("the desktop did not supply a home directory")?;
    let home = PathBuf::from(home);
    let path = home.join(NOTICE_PATH);
    if value == "official:scan-now" {
        super::official_updates::scan(&root, &home, true)?;
        return Ok(false);
    }
    if value == "scan" {
        // Only Maintainer Mode checks SeedDesk itself; asset repositories are checked for
        // everybody.
        // Publishing the mode here keeps Settings and warnings in sync even before a Mutator window
        // opens.
        let maintainer = crate::maintainer_mode(&shared_seeddesk_state_directory(&common)?);
        if let Err(error) = crate::publish_maintainer_mode(&home, maintainer) {
            eprintln!("SeedDesk could not publish Maintainer Mode: {error:#}");
        }
        let preferences = seeddesk_ui::network_activity::read_for_user()
            .map_err(anyhow::Error::msg)?
            .for_maintainer_mode(maintainer);
        // Piggybacks the rust-toolchain.toml check on the canonical background scan to update the
        // Rust row.
        // Failure costs that row one round and never aborts the dependency scan.
        if preferences.rust_releases {
            if let Err(error) = super::rust_toolchain_upgrade::scan_rust_toolchain(&root, &home) {
                eprintln!("SeedDesk could not check for a newer Rust release: {error:#}");
            }
        }
        if preferences.official_updates {
            if let Err(error) = super::official_updates::scan(&root, &home, false) {
                eprintln!("SeedDesk could not check official updates: {error:#}");
            }
        }
        let skipped = skipped_checks(&preferences);
        if skipped.len() == SCAN_CHECKS {
            return Ok(false);
        }
        let repositories = scan_host_input(&home);
        let mut command = scan_command(&root, &path, repositories.as_deref())?;
        for check in skipped {
            command.args(["--skip", check]);
        }
        if !maintainer {
            command.arg("--asset-repositories-only");
        }
        let error = command.exec();
        return Err(error).context("start the dependency update scan");
    }
    let key = value.strip_prefix("prepare:").unwrap_or(value);
    if key.starts_with("official:") {
        return super::official_updates::prepare(&root, &home, value);
    }
    if key.starts_with("updates:") {
        let (dependency, rust) = project_update_keys(key)?;
        let dependency = dependency
            .map(|_| read_bounded_owned_file(&path, MAX_NOTICE_BYTES, "dependency update report"))
            .transpose()?;
        let rust = rust
            .map(|_| super::rust_toolchain_upgrade::read_notice(&home))
            .transpose()?;
        return prepare_project_update_chat(&root, dependency.as_deref(), rust.as_deref(), value);
    }
    let bytes = read_bounded_owned_file(&path, MAX_NOTICE_BYTES, "dependency update report")?;
    prepare_dependency_update_chat(&root, &bytes, value)
}

/// Prepares a dormant upgrade chat whose durable first turn runs the scripted upgrade program
/// instead of asking a model.
/// The picker-selected model is still attached for display and takes over if the program or build
/// fails.
fn prepare_dependency_update_chat(root: &Path, bytes: &[u8], value: &str) -> Result<bool> {
    let (key, open_window) = value
        .strip_prefix("prepare:")
        .map_or((value, true), |key| (key, false));
    validate_chat_identity(key).context("invalid dependency warning")?;
    let opening = opening_from_notice(bytes, root, key)?;
    prepare_upgrade_chat(
        root,
        opening,
        FirstTurn::from(dependency_upgrade_program(bytes)?),
        open_window,
    )
}

/// The upgrade a dependency notice's press runs: across SeedDesk and the
/// asset repositories when its scan covered SeedDesk, and otherwise across
/// the asset repositories' apps alone, exactly as far as the scan looked.
fn dependency_upgrade_program(bytes: &[u8]) -> Result<ScriptedTurnProgram> {
    let document: Document =
        serde_json::from_slice(bytes).context("read the dependency update report")?;
    Ok(if document.seeddesk {
        ScriptedTurnProgram::DependencyUpgrade
    } else {
        ScriptedTurnProgram::AssetDependencyUpgrade
    })
}

fn project_update_keys(key: &str) -> Result<(Option<&str>, Option<&str>)> {
    let parts: Vec<_> = key.split(':').collect();
    ensure!(
        parts.len() == 3 && parts[0] == "updates",
        "invalid SeedDesk update warning"
    );
    let dependency = (parts[1] != "-").then_some(parts[1]);
    let rust = (parts[2] != "-").then_some(parts[2]);
    ensure!(
        dependency.is_some() || rust.is_some(),
        "empty SeedDesk update warning"
    );
    if let Some(key) = dependency {
        validate_chat_identity(key).context("invalid dependency warning")?;
    }
    if let Some(release) = rust {
        ensure!(
            super::rust_toolchain_upgrade::is_exact_release(release),
            "invalid Rust update warning"
        );
    }
    Ok((dependency, rust))
}

fn prepare_project_update_chat(
    root: &Path,
    dependencies: Option<&[u8]>,
    rust: Option<&[u8]>,
    value: &str,
) -> Result<bool> {
    let (key, open_window) = value
        .strip_prefix("prepare:")
        .map_or((value, true), |key| (key, false));
    let (dependency_key, release) = project_update_keys(key)?;
    if let (Some(key), None) = (dependency_key, release) {
        let bytes = dependencies.context("the dependency update report is missing")?;
        if dependency_upgrade_program(bytes)? == ScriptedTurnProgram::AssetDependencyUpgrade {
            let opening = opening_from_notice(bytes, root, key)?;
            return prepare_upgrade_chat(
                root,
                opening,
                ScriptedTurnProgram::AssetDependencyUpgrade.into(),
                open_window,
            );
        }
    }
    let mut opening = String::from("Update SeedDesk's Rust toolchain and dependencies automatically. If any step fails, hand the log and retained work to this chat's model. Keep every dependency policy and approval requirement.\n");
    if let Some(key) = dependency_key {
        let bytes = dependencies.context("the dependency update report is missing")?;
        let document: Document = serde_json::from_slice(bytes)?;
        ensure!(
            document
                .notice
                .as_ref()
                .is_some_and(|notice| notice.key == key),
            "The available dependency updates changed. Reopen the warnings panel and try again."
        );
        opening.push_str(&format!("\n{}\n", opening_from_notice(bytes, root, key)?));
    }
    if let Some(release) = release {
        opening.push_str(&format!(
            "\n{}\n",
            super::rust_toolchain_upgrade::opening_from_notice(
                rust.context("the Rust update report is missing")?,
                root,
                release,
            )?
        ));
    }
    validate_prepare_chat_opening(&opening)?;
    prepare_upgrade_chat(
        root,
        opening,
        ScriptedTurnProgram::ProjectUpdate.into(),
        open_window,
    )
}

/// Uses the last-used update-chat model if still offered by the picker, else the first offered
/// (disabled providers cannot accept messages after handoff).
/// With all providers disabled, falls back to the catalog's first since the scripted program needs
/// no model.
pub(super) fn upgrade_chat_agent(root: &Path) -> Result<ChatAgent> {
    let settings = MutatorSettingsStore::open(root)?.load()?;
    let offered = |model: &AgentModel| {
        AgentModel::ALL.contains(model)
            && crate::model_offered(
                *model,
                &settings.enabled_providers,
                crate::SecurityOffer::default(),
            )
    };
    Ok(settings
        .upgrade_chat_model
        .filter(offered)
        .or_else(|| AgentModel::ALL.into_iter().find(offered))
        .map_or_else(|| PickerChoice::ALL[0].agent(), ChatAgent::chosen))
}

pub(super) fn prepare_upgrade_chat(
    root: &Path,
    opening: String,
    first_turn: FirstTurn,
    open_window: bool,
) -> Result<bool> {
    let store = ChatStore::open(root)?;
    let identity = prepare_chat_with_scripted_first_turn(
        root,
        &store,
        upgrade_chat_agent(root)?,
        opening,
        Some(first_turn),
    )?;
    // The person pressed the warning to see this chat: the window the
    // desktop raises, or the one it is about to open, shows it at once.
    store.request_chat_selection(&identity);
    Ok(open_window)
}

/// Lists configured asset-repository clones (matching canonical make check) for the exec'd scanner,
/// so shared-crate bumps cover their worktrees' lockfiles.
/// Returns None if none are configured or writing fails (logged; skips asset repositories this
/// round).
fn scan_host_input(home: &Path) -> Option<PathBuf> {
    let locations = crate::asset_repository_locations()?;
    let mut clones = host_input::configured_clones(&locations);
    let scan = std::process::id();
    clones.hold(
        &locations,
        &format!("dependency-scan-{scan}"),
        Binding::Process(scan),
        now_unix_ms(),
    );
    for note in clones.notes() {
        eprintln!("{note}");
    }
    if clones.repositories.is_empty() {
        return None;
    }
    let path = home.join(SCAN_HOST_INPUT_PATH);
    let written = clones
        .host_input()
        .map_err(anyhow::Error::from)
        .and_then(|input| {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("create {}", parent.display()))?;
            }
            input
                .write(&path)
                .with_context(|| format!("write {}", path.display()))
        });
    match written {
        Ok(()) => Some(path),
        Err(error) => {
            eprintln!(
                "The dependency scan reads SeedDesk alone this time: the asset repositories \
                 could not be named for it: {error:#}"
            );
            None
        }
    }
}

/// How many kinds of check the scanner knows (`CHECKS` in the scanner).
const SCAN_CHECKS: usize = 3;

/// The kinds of check the person switched off in Settings → Network, by the
/// name the scanner's `--skip` takes.
fn skipped_checks(preferences: &seeddesk_ui::network_activity::Preferences) -> Vec<&'static str> {
    [
        (preferences.dependency_updates, "crates"),
        (preferences.native_sources, "native-sources"),
        (preferences.security_advisories, "advisories"),
    ]
    .into_iter()
    .filter(|(enabled, _)| !enabled)
    .map(|(_, check)| check)
    .collect()
}

/// Linux rejects any single argv element over 128 KiB (MAX_ARG_STRLEN); chunk embedded source to
/// fit.
const MAX_EMBEDDED_PIECE_BYTES: usize = 64 * 1024;

fn embedded_pieces(source: &str) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut rest = source;
    while !rest.is_empty() {
        let mut end = rest.len().min(MAX_EMBEDDED_PIECE_BYTES);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        let (piece, tail) = rest.split_at(end);
        pieces.push(piece);
        rest = tail;
    }
    pieces
}

fn scan_command(root: &Path, destination: &Path, repositories: Option<&Path>) -> Result<Command> {
    // Compile embedded script separately to preserve __future__ imports; argv passes __file__,
    // piece count, then pieces.
    let program = "import sys\n__file__ = sys.argv.pop(1)\n\
         exec(compile(''.join(sys.argv.pop(1) for _ in range(int(sys.argv.pop(1)))), __file__, 'exec'))";
    let pieces = embedded_pieces(AUDITOR);
    let mut command = Command::new("/usr/bin/python3");
    command
        .args(["-I", "-c", program])
        .arg(root.join("scripts/dependency_updates.py"))
        .arg(pieces.len().to_string())
        .args(&pieces)
        .arg("--root")
        .arg(root)
        .arg("--notification")
        .arg(destination)
        .stdin(Stdio::null());
    // Without the list the scanner sees SeedDesk's own apps alone; nothing
    // else may name it one.
    command.env_remove(host_input::ENVIRONMENT);
    if let Some(repositories) = repositories {
        command.env(host_input::ENVIRONMENT, repositories);
    }
    Ok(command)
}

/// The opening of the ordinary update notice whose row was pressed. Nothing
/// a notice says approves a release younger than 30 days.
fn opening_from_notice(bytes: &[u8], root: &Path, key: &str) -> Result<String> {
    let document: Document =
        serde_json::from_slice(bytes).context("read the dependency update report")?;
    ensure!(
        document.schema == 1 && document.root == root,
        "The dependency report belongs to a different checkout. Wait for the next check."
    );
    ensure!(
        !document
            .security
            .as_ref()
            .is_some_and(|security| security.key == key),
        "{SECURITY_NOTICE_REFUSAL}"
    );
    let notice = document
        .notice
        .context("These dependency updates have already been resolved.")?;
    ensure!(
        notice.key == key,
        "The available dependency updates changed. Reopen the warnings panel and try again."
    );
    ensure!(
        notice.opening == sanitize_prepared_message(&notice.opening),
        "The dependency update task could not be read. Wait for the next check."
    );
    validate_prepare_chat_opening(&notice.opening)?;
    Ok(notice.opening)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_combined_warning_prepares_one_scripted_chat_for_either_or_both_updates() {
        for (dependencies, rust) in [(true, true), (true, false), (false, true)] {
            for open_window in [true, false] {
                let (_temporary, root) = crate::tests_prelude::test_repository();
                let key = "0123456789abcdef0123456789abcdef";
                let dependency_bytes = serde_json::to_vec(&json!({"schema":1, "root":root,
                    "notice":{"key":key,"opening":"Update dependencies."}
                }))
                .unwrap();
                let rust_bytes = serde_json::to_vec(&json!({"schema":1, "root":root,
                    "notice":{"key":"1.99.0","opening":"Move SeedDesk to Rust 1.99.0."}
                }))
                .unwrap();
                let request = format!(
                    "{}updates:{}:{}",
                    if open_window { "" } else { "prepare:" },
                    if dependencies { key } else { "-" },
                    if rust { "1.99.0" } else { "-" }
                );
                assert_eq!(
                    prepare_project_update_chat(
                        &root,
                        dependencies.then_some(dependency_bytes.as_slice()),
                        rust.then_some(rust_bytes.as_slice()),
                        &request
                    )
                    .unwrap(),
                    open_window
                );
                let store = ChatStore::open(&root).unwrap();
                let chats = store.scan_chat_logs().unwrap();
                assert_eq!(chats.len(), 1);
                let identity = &chats[0].0;
                let scripted = store.read_chat_scripted_turn(identity).unwrap().unwrap();
                assert_eq!(scripted.program, ScriptedTurnProgram::ProjectUpdate);
                assert!(scripted.approvals.is_empty());
                let log = crate::open_chat_log(&store.log_path(identity))
                    .unwrap()
                    .unwrap();
                assert!(!log.has_agent_input_ever);
                assert!(!store.owner_path(identity).exists());
                let opening = store.read_chat_prepared(identity).join("\n");
                assert_eq!(opening.contains("Update dependencies."), dependencies);
                assert_eq!(opening.contains("Move SeedDesk to Rust 1.99.0."), rust);
                assert!(prepare_project_update_chat(
                    &root,
                    Some(&dependency_bytes),
                    Some(&rust_bytes),
                    &format!("updates:{key}:1.100.0")
                )
                .is_err());
                assert!(prepare_project_update_chat(
                    &root,
                    Some(&dependency_bytes),
                    Some(&rust_bytes),
                    "updates:fedcba9876543210fedcba9876543210:1.99.0"
                )
                .is_err());
            }
        }
        for invalid in [
            "updates:-:-",
            "updates:invalid:1.99.0",
            "updates:-:stable",
            "updates:-:1.99.0:extra",
        ] {
            assert!(project_update_keys(invalid).is_err());
        }
    }

    /// A notice of the asset repositories' apps alone, which a scan without
    /// Maintainer Mode writes, prepares their upgrade and nothing of
    /// SeedDesk's own, from its own row and from the combined row.
    #[test]
    fn an_asset_repositories_notice_prepares_their_upgrade_alone() {
        let key = "0123456789abcdef0123456789abcdef";
        for request in [key.to_owned(), format!("updates:{key}:-")] {
            let (_temporary, root) = crate::tests_prelude::test_repository();
            let opening = "Update the Cargo dependencies of your asset repositories' apps.";
            let bytes = serde_json::to_vec(&json!({
                "schema": 1, "root": root, "seeddesk": false,
                "notice": { "key": key, "opening": opening }
            }))
            .unwrap();
            let prepared = if request.starts_with("updates:") {
                prepare_project_update_chat(&root, Some(&bytes), None, &request)
            } else {
                prepare_dependency_update_chat(&root, &bytes, &request)
            };
            assert!(prepared.unwrap());
            let reader = ChatStore::open(&root).unwrap();
            let chats = reader.scan_chat_logs().unwrap();
            let identity = &chats[0].0;
            assert_eq!(
                reader.read_chat_prepared(identity),
                vec![opening.to_owned()]
            );
            let scripted = reader
                .read_chat_scripted_turn(identity)
                .unwrap()
                .expect("the upgrade chat records its scripted first turn");
            assert_eq!(
                scripted.program,
                ScriptedTurnProgram::AssetDependencyUpgrade
            );
        }
    }

    #[test]
    fn dependency_warning_prepares_a_discoverable_dormant_chat_in_both_window_modes() {
        for open_window in [false, true] {
            let (_temporary, root) = crate::tests_prelude::test_repository();
            let key = "0123456789abcdef0123456789abcdef";
            let opening = "Update crate 1.0.0 -> 1.1.0\nKeep the 30-day rule.";
            let bytes = serde_json::to_vec(&json!({
                "schema": 1, "root": root, "notice": { "key": key, "opening": opening }
            }))
            .unwrap();
            let request = if open_window {
                key.to_owned()
            } else {
                format!("prepare:{key}")
            };
            assert_eq!(
                prepare_dependency_update_chat(&root, &bytes, &request).unwrap(),
                open_window
            );
            let reader = ChatStore::open(&root).unwrap();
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
            assert!(log.messages.is_empty());
            assert!(!log.has_agent_input_ever);
            assert!(!reader.owner_path(identity).exists());
            assert!(!reader.session_path(identity).exists());
            // Binds the durable scripted first turn to the exact worktree base commit so an
            // interrupted run can never be re-applied on top of itself.
            let scripted = reader
                .read_chat_scripted_turn(identity)
                .unwrap()
                .expect("the upgrade chat records its scripted first turn");
            assert_eq!(scripted.program, ScriptedTurnProgram::DependencyUpgrade);
            assert_eq!(
                scripted.base_oid,
                ChatWorkspace::canonical_base(&root).unwrap().1
            );
            assert_eq!(log.header.agent, upgrade_chat_agent(&root).unwrap());
            let peer = crate::tests_prelude::independently_reopened_chat_store(&reader);
            let noticed = peer.take_chat_changes();
            assert_eq!(
                peer.take_chat_selection_request(&noticed).as_deref(),
                Some(identity.as_str())
            );
            assert!(prepare_dependency_update_chat(&root, &bytes, "prepare:invalid").is_err());
        }
    }

    /// Opens a worktree in every configured asset repository alongside SeedDesk, each pinned to its
    /// clone's branch tip when the warning was pressed.
    #[test]
    fn an_upgrade_chat_starts_with_a_worktree_in_every_configured_asset_repository() {
        seeddesk_test_seal::seal_test!();
        let fixture = crate::workspace::app_worktrees_tests::AssetRepositoryFixture::new();
        let apps = fixture.add("our-apps", &[("README.md", "apps\n")]);
        fixture.add("blank-apps", &[]);
        let tip = crate::existing_commit(&apps.clone, "HEAD")
            .unwrap()
            .unwrap();
        let (_temporary, root) = crate::tests_prelude::test_repository();
        let key = "0123456789abcdef0123456789abcdef";
        let bytes = serde_json::to_vec(&json!({
            "schema": 1, "root": root, "notice": { "key": key, "opening": "Update crate 1.0.0 -> 1.1.0" }
        }))
        .unwrap();
        prepare_dependency_update_chat(&root, &bytes, &format!("prepare:{key}")).unwrap();
        let store = ChatStore::open(&root).unwrap();
        let chats = store.scan_chat_logs().unwrap();
        let identity = &chats[0].0;
        let recorded = store.read_chat_worktrees(identity).unwrap();
        let ours = recorded
            .repository("our-apps")
            .expect("asked for in our-apps");
        assert!(!ours.opened, "nothing is created before the chat is opened");
        assert_eq!(
            (ours.start_oid.as_str(), ours.base_oid.as_str()),
            (tip.as_str(), tip.as_str())
        );
        assert_eq!(ours.base_branch, "main");
        let blank = recorded
            .repository("blank-apps")
            .expect("asked for in blank-apps");
        assert!(crate::is_unborn_start(&blank.start_oid));
        assert!(recorded
            .repository(crate::SEEDDESK_REPOSITORY_NAME)
            .is_some());

        let header = crate::open_chat_log(&store.log_path(identity))
            .unwrap()
            .unwrap()
            .header;
        let workspace = ChatWorkspace::open_stored_directory(&store, &root, &header).unwrap();
        assert!(workspace.has_worktree());
        let opened = workspace
            .app_worktree("our-apps")
            .expect("its our-apps worktree");
        assert_eq!(crate::test_git::git_head(&opened.path), tip);
        assert!(workspace.app_worktree("blank-apps").is_some());
        let recorded = store.read_chat_worktrees(identity).unwrap();
        assert!(
            recorded.worktrees.iter().all(|record| record.opened),
            "{recorded:?}"
        );
    }

    /// The scanner sees exactly the repositories it is handed: the list the
    /// scan wrote, or none at all, never one the desktop happened to inherit.
    #[test]
    fn the_scanner_is_named_only_the_repositories_the_scan_wrote() {
        let root = Path::new("/checkout");
        let named = |command: &Command| {
            command
                .get_envs()
                .find(|(name, _)| *name == host_input::ENVIRONMENT)
                .map(|(_, value)| value.map(PathBuf::from))
        };
        let list = Path::new("/home/someone/.local/state/seeddesk/list.json");
        let command = scan_command(root, Path::new("/unused"), Some(list)).unwrap();
        assert_eq!(named(&command), Some(Some(list.to_path_buf())));
        let command = scan_command(root, Path::new("/unused"), None).unwrap();
        assert_eq!(named(&command), Some(None), "an inherited list is removed");
    }

    /// However long the scanner grows, no argument it reaches Python in may
    /// exceed what Linux accepts for one argument, and the pieces rejoin to
    /// exactly the embedded source.
    #[test]
    fn the_embedded_scanner_arrives_in_pieces_linux_accepts() {
        let pieces = embedded_pieces(AUDITOR);
        assert_eq!(pieces.concat(), AUDITOR);
        assert!(pieces
            .iter()
            .all(|piece| !piece.is_empty() && piece.len() <= MAX_EMBEDDED_PIECE_BYTES));
        let wide = "é".repeat(MAX_EMBEDDED_PIECE_BYTES);
        let pieces = embedded_pieces(&wide);
        assert_eq!(pieces.concat(), wide);
        assert!(pieces
            .iter()
            .all(|piece| piece.len() <= MAX_EMBEDDED_PIECE_BYTES));
        assert!(embedded_pieces("").is_empty());
    }

    #[test]
    fn embedded_dependency_scanner_loads_its_policy_and_catalog() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let output = scan_command(&root, Path::new("/unused"), None)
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

    /// An upgrade chat starts on a model whose provider is enabled, as the
    /// picker would offer it; with every provider off it is still made,
    /// because its program needs no model.
    #[test]
    fn an_upgrade_chat_is_created_on_an_enabled_provider() {
        let (_temporary, root) = crate::tests_prelude::test_repository_with_providers();
        let settings = MutatorSettingsStore::open(&root).unwrap();
        settings
            .set_provider_enabled(Backend::Codex, false)
            .unwrap();
        let expected = AgentModel::ALL
            .into_iter()
            .find(|model| model.backend() != Some(Backend::Codex) && !model.is_security_model())
            .unwrap();
        assert_eq!(
            upgrade_chat_agent(&root).unwrap(),
            ChatAgent::chosen(expected)
        );
        prepare_upgrade_chat(
            &root,
            "Upgrade the dependencies.".to_owned(),
            FirstTurn::from(ScriptedTurnProgram::DependencyUpgrade),
            false,
        )
        .unwrap();
        let store = ChatStore::open(&root).unwrap();
        let chats = store.scan_chat_logs().unwrap();
        let log = crate::open_chat_log(&store.log_path(&chats[0].0))
            .unwrap()
            .unwrap();
        assert_eq!(log.header.agent, ChatAgent::chosen(expected));
        for backend in Backend::ALL {
            settings.set_provider_enabled(backend, false).unwrap();
        }
        assert_eq!(
            upgrade_chat_agent(&root).unwrap(),
            PickerChoice::ALL[0].agent()
        );
    }

    /// The next upgrade chat is prepared on the model the person last
    /// started one on, and on the picker's first again once that model's
    /// provider is switched off.
    #[test]
    fn an_upgrade_chat_is_created_on_the_model_the_last_one_started_on() {
        let (_temporary, root) = crate::tests_prelude::test_repository_with_providers();
        let settings = MutatorSettingsStore::open(&root).unwrap();
        let first = upgrade_chat_agent(&root).unwrap();
        let remembered = AgentModel::ALL
            .into_iter()
            .rev()
            .find(|model| {
                ChatAgent::chosen(*model) != first
                    && crate::model_offered(
                        *model,
                        &settings.load().unwrap().enabled_providers,
                        crate::SecurityOffer::default(),
                    )
            })
            .unwrap();
        settings.remember_upgrade_chat_model(remembered).unwrap();
        assert_eq!(
            upgrade_chat_agent(&root).unwrap(),
            ChatAgent::chosen(remembered)
        );
        prepare_upgrade_chat(
            &root,
            "Upgrade the dependencies.".to_owned(),
            FirstTurn::from(ScriptedTurnProgram::DependencyUpgrade),
            false,
        )
        .unwrap();
        let store = ChatStore::open(&root).unwrap();
        let chats = store.scan_chat_logs().unwrap();
        let log = crate::open_chat_log(&store.log_path(&chats[0].0))
            .unwrap()
            .unwrap();
        assert_eq!(log.header.agent, ChatAgent::chosen(remembered));

        settings
            .set_provider_enabled(remembered.backend().unwrap(), false)
            .unwrap();
        let enabled = settings.load().unwrap().enabled_providers;
        let fallback = AgentModel::ALL
            .into_iter()
            .find(|model| crate::model_offered(*model, &enabled, crate::SecurityOffer::default()))
            .map_or_else(|| PickerChoice::ALL[0].agent(), ChatAgent::chosen);
        assert_eq!(upgrade_chat_agent(&root).unwrap(), fallback);
    }

    #[test]
    fn an_ordinary_prepared_chat_records_no_scripted_turn() {
        // Nothing else the Mutator prepares runs a program: a chat with no
        // record starts its model on its opening, exactly as it always did.
        let (_temporary, root) = crate::tests_prelude::test_repository();
        let store = ChatStore::open(&root).unwrap();
        let identity = crate::create_dormant_prepared_chat(
            &root,
            &store,
            1,
            PickerChoice::ALL[0].agent(),
            "Start the ordinary way.".to_owned(),
            None,
        )
        .unwrap();
        assert!(store.read_chat_scripted_turn(&identity).unwrap().is_none());
    }

    #[test]
    fn a_scripted_turn_record_this_version_cannot_read_is_refused_not_ignored() {
        // Reading it as an absence would start the chat's model on an opening
        // written for a program, which is the one outcome this record exists
        // to prevent.
        let (_temporary, root) = crate::tests_prelude::test_repository();
        let store = ChatStore::open(&root).unwrap();
        let identity = "0123456789abcdef0123456789abcdef";
        for unreadable in [
            br#"{"schema":2,"program":"dependency-upgrade","base_oid":"a"}"#.to_vec(),
            br#"{"schema":1,"program":"something-else","base_oid":"a"}"#.to_vec(),
            b"not a record at all".to_vec(),
        ] {
            seeddesk_atomic_file::write(store.scripted_turn_path(identity), &unreadable).unwrap();
            assert!(store.read_chat_scripted_turn(identity).is_err());
        }
        store.clear_chat_scripted_turn(identity).unwrap();
        assert!(store.read_chat_scripted_turn(identity).unwrap().is_none());
    }

    #[test]
    fn warning_click_requires_the_displayed_report_and_keeps_the_versions() {
        let key = "0123456789abcdef0123456789abcdef";
        let bytes = serde_json::to_vec(&json!({
            "schema": 1, "root": "/repo", "notice": {
                "key": key, "opening": "Update crate 1.0.0 -> 1.1.0\nKeep the 30-day rule."
            }
        }))
        .unwrap();
        assert!(opening_from_notice(&bytes, Path::new("/repo"), key)
            .unwrap()
            .contains("1.0.0 -> 1.1.0"));
        assert!(opening_from_notice(&bytes, Path::new("/another"), key).is_err());
        assert!(opening_from_notice(&bytes, Path::new("/repo"), "outdated").is_err());
        let resolved = br#"{"schema":1,"root":"/repo","notice":null}"#;
        assert!(opening_from_notice(resolved, Path::new("/repo"), key).is_err());
    }

    /// The security-fix notice prepares no chat: a press of its key, from a
    /// desktop that still offered one, is told to start a chat instead, and
    /// the ordinary notice's chat carries nothing of it.
    #[test]
    fn the_security_fix_notice_prepares_no_chat_and_approves_nothing() {
        let ordinary = "0123456789abcdef0123456789abcdef";
        let security = "fedcba9876543210fedcba9876543210";
        let bytes = serde_json::to_vec(&json!({
            "schema": 1, "root": "/repo",
            "notice": {"key": ordinary, "opening": "Update."},
            "security": {"key": security, "detail": "xwayland 24.1.15.", "notice": "Adopt it."},
        }))
        .unwrap();
        let refused = opening_from_notice(&bytes, Path::new("/repo"), security)
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("start a chat and say which release"),
            "{refused}"
        );
        assert_eq!(
            opening_from_notice(&bytes, Path::new("/repo"), ordinary).unwrap(),
            "Update."
        );
        let only_security = serde_json::to_vec(&json!({
            "schema": 1, "root": "/repo", "notice": null,
            "security": {"key": security, "detail": "xwayland 24.1.15.", "notice": "Adopt it."},
        }))
        .unwrap();
        assert!(opening_from_notice(&only_security, Path::new("/repo"), security).is_err());
        assert!(opening_from_notice(&only_security, Path::new("/repo"), ordinary).is_err());
    }

    /// The scanner is told exactly which checks the person switched off, and
    /// a check nobody switched on is one of them.
    #[test]
    fn switched_off_checks_reach_the_scanner_as_skips() {
        use seeddesk_ui::network_activity::Preferences;
        assert_eq!(
            skipped_checks(&Preferences::default()).len(),
            SCAN_CHECKS,
            "nothing saved skips every check"
        );
        let mut preferences = Preferences::ENABLED;
        assert!(skipped_checks(&preferences).is_empty());
        preferences.native_sources = false;
        preferences.security_advisories = false;
        assert_eq!(
            skipped_checks(&preferences),
            ["native-sources", "advisories"]
        );
        preferences.dependency_updates = false;
        assert_eq!(skipped_checks(&preferences).len(), SCAN_CHECKS);
    }
}
