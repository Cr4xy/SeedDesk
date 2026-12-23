//! Dependency approval judgement, hold, early check, and person actions.
//!
//! The running Merge Manager — never the candidate's own scripts — judges
//! young releases (< 30 days) and not-established crates in the tree being
//! landed. It reads the integration commit as plain Git data, extracts the
//! Python judge from Git objects of the commit the running build was built
//! from (`build_id()`), and compares the judge's JSON answer against the
//! person's two external CSV receipt lists.

use super::*;
use seeddesk_workflow::preview_closure::{GitRevisionTree, RevisionTree};

pub(super) const UNIDENTIFIED_BUILD_MESSAGE: &str =
    "This SeedDesk was not built from a commit; run make run-fast, then Restart SeedDesk.";
pub(super) const UNCHANGED_DECLINE_HAND_BACK_MESSAGE: &str =
    "Nothing changed; approve the release in the Merge Manager instead.";
pub(super) const DEPENDENCY_JUDGE_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const MAX_DEPENDENCY_JUDGE_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
const DEPENDENCY_JUDGE_RETRYABLE_EXIT: i32 = 2;
const DEPENDENCY_JUDGE_DIR: &str = "dependency-judge";
const DEPENDENCY_DATE_CACHE_FILE: &str = "dependency-dates.json";
/// Must not live under DEPENDENCY_JUDGE_DIR, which extract_judge_scripts prunes.
const DEPENDENCY_RECORDS_DIRECTORY: &str = "dependency-records";
/// How often the Merge Manager asks whether the crate standing table is due.
const STANDING_REFRESH_INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);
/// Must exceed the VM guest's copied table age so fresh guests skip downloading at startup.
const STANDING_REFRESH_AT_START_DAYS: u32 = 7;
/// The table's age at which the 12-hourly check rebuilds it, so it stays
/// under about six and a half days, below the seven a landing accepts.
const STANDING_REFRESH_AHEAD_DAYS: u32 = 6;
const MAX_TREE_FILE_BYTES: usize = 16 * 1024 * 1024;

#[cfg(all(not(test), feature = "harness-clock"))]
pub(super) const HARNESS_DEPENDENCY_APPROVALS_HOME_ENV: &str =
    "SEEDDESK_HARNESS_MERGE_MANAGER_DEPENDENCY_APPROVALS_HOME";
#[cfg(all(not(test), feature = "harness-clock"))]
pub(super) const HARNESS_DEPENDENCY_JUDGE_ENV: &str =
    "SEEDDESK_HARNESS_MERGE_MANAGER_DEPENDENCY_JUDGE";

pub(super) const JUDGE_SCRIPT_FILES: [&str; 8] = [
    "scripts/landing_dependencies.py",
    "scripts/dependency_security.py",
    "scripts/crate_standing.py",
    "scripts/dependency_record_cache.py",
    "scripts/native_sources.py",
    "scripts/release_signatures.py",
    "scripts/lock_context.py",
    "scripts/atomic_file.py",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RepositoryJudgeTarget {
    pub(super) name: String,
    pub(super) clone_path: PathBuf,
    pub(super) base_oid: Option<String>,
    pub(super) oid: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct JudgeTreeTarget {
    pub(super) commit_oid: String,
    pub(super) seeddesk_has_work: bool,
    pub(super) repositories: Vec<RepositoryJudgeTarget>,
}

impl JudgeTreeTarget {
    pub(super) fn repository_commits(&self) -> Vec<RepositoryCommit> {
        self.repositories
            .iter()
            .map(|repo| RepositoryCommit {
                name: repo.name.clone(),
                oid: repo.oid.clone(),
            })
            .collect()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct JudgeOutput {
    pub(super) schema: u32,
    #[serde(default)]
    pub(super) releases: Vec<DependencyApprovalRelease>,
    #[serde(default)]
    pub(super) refusals: Vec<String>,
}

impl JudgeOutput {
    pub(super) fn empty() -> Self {
        Self {
            schema: 1,
            releases: Vec::new(),
            refusals: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum JudgeRunError {
    UnidentifiedBuild,
    Retryable(String),
}

#[cfg(test)]
pub(super) type DependencyJudgeHook = Arc<
    dyn Fn(&ManagerPaths, &JudgeTreeTarget) -> std::result::Result<JudgeOutput, JudgeRunError>
        + Send
        + Sync,
>;

/// Resolve the home directory whose `~/.local/share/seeddesk/dependency-approvals/v1/`
/// CSV files act as the switch and receipt lists.
pub(super) fn resolve_dependency_approvals_home() -> Option<PathBuf> {
    #[cfg(test)]
    {
        None
    }
    #[cfg(all(not(test), feature = "harness-clock"))]
    {
        if harness_validation_command().is_some() {
            return env::var_os(HARNESS_DEPENDENCY_APPROVALS_HOME_ENV)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .filter(|path| path.is_absolute());
        }
        account_home()
    }
    #[cfg(all(not(test), not(feature = "harness-clock")))]
    {
        account_home()
    }
}

#[cfg(not(test))]
fn account_home() -> Option<PathBuf> {
    let uid = unsafe { libc::geteuid() };
    seeddesk_core::authentication::identity::by_uid(uid)
        .ok()
        .map(|identity| identity.home)
}

pub(super) fn build_commit_oid(raw_build_id: &str) -> Option<&str> {
    let stripped = raw_build_id.strip_suffix("-dirty").unwrap_or(raw_build_id);
    if stripped.len() == 40 && stripped.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Some(stripped)
    } else {
        None
    }
}

/// Extract the running build's Python judge modules from Git objects of
/// `raw_build_id`'s commit into a private directory inside `state_directory`.
pub(super) fn extract_judge_scripts(
    repository_root: &Path,
    state_directory: &Path,
    raw_build_id: &str,
) -> std::result::Result<PathBuf, JudgeRunError> {
    let commit = build_commit_oid(raw_build_id).ok_or(JudgeRunError::UnidentifiedBuild)?;
    let tree = GitRevisionTree::at(repository_root, commit)
        .map_err(|_| JudgeRunError::UnidentifiedBuild)?;
    for path in JUDGE_SCRIPT_FILES {
        if !tree.entries().contains_key(path) {
            return Err(JudgeRunError::Retryable(format!(
                "running build commit {commit} does not contain {path}"
            )));
        }
    }
    let root = state_directory.join(DEPENDENCY_JUDGE_DIR);
    fs::create_dir_all(&root).map_err(|error| {
        JudgeRunError::Retryable(format!(
            "create dependency judge directory {}: {error}",
            root.display()
        ))
    })?;
    let _ = fs::set_permissions(&root, fs::Permissions::from_mode(0o700));

    let destination = root.join(commit);
    fs::create_dir_all(&destination).map_err(|error| {
        JudgeRunError::Retryable(format!(
            "create dependency judge directory {}: {error}",
            destination.display()
        ))
    })?;
    let _ = fs::set_permissions(&destination, fs::Permissions::from_mode(0o700));

    for relative in JUDGE_SCRIPT_FILES {
        let filename = Path::new(relative)
            .file_name()
            .expect("judge script path has a filename");
        let bytes = tree.read(relative).map_err(|error| {
            JudgeRunError::Retryable(format!(
                "read {relative} from running build commit {commit}: {error:#}"
            ))
        })?;
        let target = destination.join(filename);
        let mut replacing =
            seeddesk_atomic_file::Replacing::create_exact(&target).map_err(|error| {
                JudgeRunError::Retryable(format!(
                    "stage dependency judge file {}: {error}",
                    target.display()
                ))
            })?;
        replacing.write_all(&bytes).map_err(|error| {
            JudgeRunError::Retryable(format!(
                "write dependency judge file {}: {error}",
                target.display()
            ))
        })?;
        replacing
            .commit_with_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|error| {
                JudgeRunError::Retryable(format!(
                    "publish dependency judge file {}: {error}",
                    target.display()
                ))
            })?;
    }

    if let Ok(entries) = fs::read_dir(&root) {
        for entry in entries.flatten() {
            if entry.file_name() != OsStr::new(commit) {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }

    Ok(destination.join("landing_dependencies.py"))
}

fn read_optional_utf8(
    tree: &GitRevisionTree,
    path: &str,
) -> std::result::Result<Option<String>, JudgeRunError> {
    if !tree.entries().contains_key(path) {
        return Ok(None);
    }
    let bytes = tree.read(path).map_err(|error| {
        JudgeRunError::Retryable(format!("read {path} from Git tree: {error:#}"))
    })?;
    if bytes.len() > MAX_TREE_FILE_BYTES {
        return Err(JudgeRunError::Retryable(format!(
            "{path} exceeds the {MAX_TREE_FILE_BYTES}-byte limit"
        )));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| JudgeRunError::Retryable(format!("{path} is not valid UTF-8")))?;
    Ok(Some(text))
}

#[derive(Serialize)]
struct JudgeAuditInput {
    source: String,
    content: String,
}

#[derive(Serialize)]
struct JudgeLockfileInput {
    source: String,
    scope: String,
    repository: Option<String>,
    content: String,
}

#[derive(Serialize)]
struct JudgeRepoSettingsInput {
    base: Option<String>,
    head: Option<String>,
}

#[derive(Serialize)]
struct JudgeInputDocument {
    schema: u32,
    date_cache_path: PathBuf,
    records_directory: PathBuf,
    freshness_script: Option<String>,
    root_freshness_script: Option<String>,
    xwayland_recipe: Option<String>,
    seeddesk_audits: Vec<JudgeAuditInput>,
    root_audits: Vec<JudgeAuditInput>,
    repository_audits: BTreeMap<String, Vec<JudgeAuditInput>>,
    repository_settings: BTreeMap<String, JudgeRepoSettingsInput>,
    lockfiles: Vec<JudgeLockfileInput>,
}

/// Read the integration commit(s) strictly as Git regular-file objects and
/// serialize the schema-1 JSON stdin payload for `scripts/landing_dependencies.py`.
/// Returns `Ok(None)` when there is nothing to judge (no lockfiles and no recipe).
pub(super) fn collect_judge_input_json(
    paths: &ManagerPaths,
    target: &JudgeTreeTarget,
) -> std::result::Result<Option<Vec<u8>>, JudgeRunError> {
    let seeddesk_tree =
        GitRevisionTree::at(&paths.repository_root, &target.commit_oid).map_err(|error| {
            JudgeRunError::Retryable(format!(
                "read SeedDesk tree at {}: {error:#}",
                target.commit_oid
            ))
        })?;
    let freshness_script = read_optional_utf8(&seeddesk_tree, "scripts/dependency_security.py")?;
    let mut seeddesk_audits = Vec::new();
    if let Some(content) = read_optional_utf8(&seeddesk_tree, "supply-chain/audits.toml")? {
        seeddesk_audits.push(JudgeAuditInput {
            source: "supply-chain/audits.toml".to_owned(),
            content,
        });
    }

    let mut root_freshness_script = None;
    let mut xwayland_recipe = None;
    let mut root_audits = Vec::new();
    let mut lockfiles = Vec::new();

    if target.seeddesk_has_work {
        root_freshness_script =
            read_optional_utf8(&seeddesk_tree, "root/scripts/dependency_security.py")?;
        xwayland_recipe = read_optional_utf8(&seeddesk_tree, "scripts/xwayland_server.py")?;
        if let Some(content) = read_optional_utf8(&seeddesk_tree, "root/supply-chain/audits.toml")?
        {
            root_audits.push(JudgeAuditInput {
                source: "root/supply-chain/audits.toml".to_owned(),
                content,
            });
        }
        for path in seeddesk_tree.entries().keys() {
            if path == "Cargo.lock" || path.ends_with("/Cargo.lock") {
                let Some(content) = read_optional_utf8(&seeddesk_tree, path)? else {
                    continue;
                };
                let scope = if path.starts_with("root/") {
                    "root"
                } else {
                    "seeddesk"
                };
                lockfiles.push(JudgeLockfileInput {
                    source: path.clone(),
                    scope: scope.to_owned(),
                    repository: None,
                    content,
                });
            }
        }
    }

    let mut repository_audits = BTreeMap::new();
    let mut repository_settings = BTreeMap::new();
    for repo in &target.repositories {
        let head_tree = GitRevisionTree::at(&repo.clone_path, &repo.oid).map_err(|error| {
            JudgeRunError::Retryable(format!(
                "read asset repository {} tree at {}: {error:#}",
                repo.name, repo.oid
            ))
        })?;
        let head_settings = read_optional_utf8(&head_tree, "seeddesk-app-repository.toml")?;
        let base_settings = match &repo.base_oid {
            Some(base_oid) => {
                let base_tree =
                    GitRevisionTree::at(&repo.clone_path, base_oid).map_err(|error| {
                        JudgeRunError::Retryable(format!(
                            "read asset repository {} base tree at {}: {error:#}",
                            repo.name, base_oid
                        ))
                    })?;
                read_optional_utf8(&base_tree, "seeddesk-app-repository.toml")?
            }
            None => None,
        };
        repository_settings.insert(
            repo.name.clone(),
            JudgeRepoSettingsInput {
                base: base_settings,
                head: head_settings,
            },
        );
        if let Some(content) = read_optional_utf8(&head_tree, "supply-chain/audits.toml")? {
            repository_audits.insert(
                repo.name.clone(),
                vec![JudgeAuditInput {
                    source: format!("{}/supply-chain/audits.toml", repo.name),
                    content,
                }],
            );
        }
        for path in head_tree.entries().keys() {
            if path == "Cargo.lock" || path.ends_with("/Cargo.lock") {
                let Some(content) = read_optional_utf8(&head_tree, path)? else {
                    continue;
                };
                lockfiles.push(JudgeLockfileInput {
                    source: format!("{}/{path}", repo.name),
                    scope: "repository".to_owned(),
                    repository: Some(repo.name.clone()),
                    content,
                });
            }
        }
    }

    if lockfiles.is_empty() && xwayland_recipe.is_none() {
        return Ok(None);
    }

    let document = JudgeInputDocument {
        schema: 1,
        date_cache_path: paths.state_directory.join(DEPENDENCY_DATE_CACHE_FILE),
        // Private records hold only judge-fetched index/listing data, isolated from sandboxed
        // builds/tests; the crate standing table is host-only and unwritable by sandboxes.
        records_directory: paths.state_directory.join(DEPENDENCY_RECORDS_DIRECTORY),
        freshness_script,
        root_freshness_script,
        xwayland_recipe,
        seeddesk_audits,
        root_audits,
        repository_audits,
        repository_settings,
        lockfiles,
    };
    let encoded = serde_json::to_vec(&document)
        .map_err(|error| JudgeRunError::Retryable(format!("encode judge input JSON: {error}")))?;
    Ok(Some(encoded))
}

fn minimal_judge_python_command(script_path: &Path) -> Command {
    let mut command = Command::new("/usr/bin/python3");
    minimal_judge_python_environment(&mut command, script_path);
    command
}

/// The judge's cleared environment and isolated interpreter flags, on
/// `command`, which runs `/usr/bin/python3` directly or through the
/// background-work enrollment.
fn minimal_judge_python_environment(command: &mut Command, script_path: &Path) {
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .env("LC_ALL", "C.UTF-8")
        .env("TMPDIR", "/tmp")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .arg("-I")
        .arg("-B")
        .arg(script_path);
}

fn execute_judge_command(
    mut command: Command,
    stdin_json: Vec<u8>,
) -> std::result::Result<JudgeOutput, JudgeRunError> {
    let output = run_bounded_command_with_input(
        &mut command,
        Some(stdin_json),
        DEPENDENCY_JUDGE_TIMEOUT,
        MAX_DEPENDENCY_JUDGE_OUTPUT_BYTES,
        "landing dependency judge",
    )
    .map_err(|error| JudgeRunError::Retryable(format!("{error:#}")))?;

    if output.status.success() {
        let parsed: JudgeOutput = serde_json::from_slice(&output.stdout).map_err(|error| {
            JudgeRunError::Retryable(format!("decode landing dependency judge output: {error}"))
        })?;
        if parsed.schema != 1 {
            return Err(JudgeRunError::Retryable(format!(
                "unsupported landing dependency judge schema {}",
                parsed.schema
            )));
        }
        return Ok(parsed);
    }
    let detail = bounded_output(if output.stderr.is_empty() {
        &output.stdout
    } else {
        &output.stderr
    });
    let detail = detail.trim();
    if output.status.code() == Some(DEPENDENCY_JUDGE_RETRYABLE_EXIT) && !detail.is_empty() {
        return Err(JudgeRunError::Retryable(detail.to_owned()));
    }
    Err(JudgeRunError::Retryable(if detail.is_empty() {
        format!("landing dependency judge exited with {}", output.status)
    } else {
        detail.to_owned()
    }))
}

pub(super) fn run_dependency_judge(
    paths: &ManagerPaths,
    #[cfg(test)] hook: Option<&DependencyJudgeHook>,
    target: &JudgeTreeTarget,
) -> std::result::Result<JudgeOutput, JudgeRunError> {
    #[cfg(test)]
    {
        if let Some(hook) = hook {
            return hook(paths, target);
        }
        if paths.dependency_approvals_home.is_none() {
            return Ok(JudgeOutput::empty());
        }
    }
    #[cfg(all(not(test), feature = "harness-clock"))]
    {
        if harness_validation_command().is_some() {
            if let Some(program) = env::var_os(HARNESS_DEPENDENCY_JUDGE_ENV)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
            {
                let Some(stdin_json) = collect_judge_input_json(paths, target)? else {
                    return Ok(JudgeOutput::empty());
                };
                let mut command = Command::new(program);
                command
                    .env_clear()
                    .env("PATH", "/usr/bin:/bin")
                    .env("LANG", "C.UTF-8")
                    .env("LC_ALL", "C.UTF-8")
                    .env("TMPDIR", "/tmp")
                    .env("PYTHONDONTWRITEBYTECODE", "1");
                return execute_judge_command(command, stdin_json);
            }
            if paths.dependency_approvals_home.is_none() {
                return Ok(JudgeOutput::empty());
            }
        }
    }

    let script_path =
        extract_judge_scripts(&paths.repository_root, &paths.state_directory, build_id())?;
    let Some(stdin_json) = collect_judge_input_json(paths, target)? else {
        return Ok(JudgeOutput::empty());
    };
    let command = minimal_judge_python_command(&script_path);
    execute_judge_command(command, stdin_json)
}

/// Compare the Python judge's findings against the two external CSV receipt
/// files. Nothing else decides whether a release is admitted.
pub(super) fn evaluate_against_csvs(
    home: Option<&Path>,
    output: JudgeOutput,
) -> std::result::Result<(Vec<DependencyApprovalRelease>, Vec<String>), String> {
    let (young_list, unestablished_list) = match home {
        Some(home) => {
            let young = read_young_release_approvals(home).map_err(|error| format!("{error:#}"))?;
            let unestablished =
                read_unestablished_crate_approvals(home).map_err(|error| format!("{error:#}"))?;
            (young, unestablished)
        }
        None => (ApprovalFileState::Absent, ApprovalFileState::Absent),
    };

    let mut remaining = Vec::new();
    for mut release in output.releases {
        release.reason = bounded(&release.reason);
        if !release.listed {
            // An unlisted young release or undeclared unestablished crate is
            // never admitted, even if a receipt exists or the CSV file is absent.
            remaining.push(release);
            continue;
        }
        let admitted = match release.kind {
            DependencyApprovalKind::YoungRelease => match &young_list {
                ApprovalFileState::Absent => true,
                ApprovalFileState::Active(receipts) => receipts.iter().any(|receipt| {
                    receipt.matches(
                        &release.ecosystem,
                        &release.name,
                        &release.version,
                        &release.sha256,
                    )
                }),
            },
            DependencyApprovalKind::UnestablishedCrate => match &unestablished_list {
                ApprovalFileState::Absent => true,
                ApprovalFileState::Active(receipts) => receipts.iter().any(|receipt| {
                    receipt.matches(
                        &release.ecosystem,
                        &release.name,
                        &release.version,
                        &release.sha256,
                        &release.criteria,
                    )
                }),
            },
        };
        if !admitted {
            remaining.push(release);
        }
    }

    let refusals = output
        .refusals
        .into_iter()
        .map(|refusal| bounded(&refusal))
        .collect();
    Ok((remaining, refusals))
}

pub(super) fn set_dependency_approval_locked(
    shared: &Shared,
    state: &mut RuntimeState,
    question: Option<DependencyApprovalQuestion>,
) -> Result<bool> {
    if state.dependency_approval == question {
        return Ok(false);
    }
    state.dependency_approval = question.clone();
    shared.record_event_locked(
        state,
        ManagerEventKind::DependencyApprovalChanged {
            question: question.map(Box::new),
        },
    )?;
    Ok(true)
}

pub(super) fn clear_dependency_approval_locked(
    shared: &Shared,
    state: &mut RuntimeState,
) -> Result<bool> {
    let mut changed = false;
    if state.persistent.open_dependency_decline.take().is_some() {
        shared.persist_locked(state)?;
        changed = true;
    }
    state.pending_dependency_decline = None;
    state.dependency_verified_repositories.clear();
    if set_dependency_approval_locked(shared, state, None)? {
        changed = true;
    }
    Ok(changed)
}

fn build_repository_judge_targets(
    shared: &Shared,
    integrations: &[RepositoryIntegration],
) -> std::result::Result<Vec<RepositoryJudgeTarget>, JudgeRunError> {
    let pending: Vec<&RepositoryIntegration> = integrations
        .iter()
        .filter(|integration| integration.has_work())
        .collect();
    if pending.is_empty() {
        return Ok(Vec::new());
    }
    let locations = repository_locations(shared).map_err(|error| {
        JudgeRunError::Retryable(format!(
            "asset repository locations could not be read: {error:#}"
        ))
    })?;
    let mut targets = Vec::with_capacity(pending.len());
    for integration in pending {
        let Some(oid) = integration.oid.clone() else {
            continue;
        };
        let (name, clone_path) =
            existing_repository_clone(locations, &integration.name).map_err(|error| {
                JudgeRunError::Retryable(format!(
                    "asset repository {} clone could not be located: {error:#}",
                    integration.name
                ))
            })?;
        targets.push(RepositoryJudgeTarget {
            name: name.to_string(),
            clone_path,
            base_oid: integration.base_oid.clone(),
            oid,
        });
    }
    Ok(targets)
}

pub(super) fn ensure_dependencies_approved_for_landing(
    shared: &Shared,
    checkpoint: Option<&(String, String)>,
    repositories_ready: bool,
    canonical_oid: &str,
) -> Result<LandingProgress> {
    if checkpoint.is_none() && !repositories_ready {
        return Ok(LandingProgress::NotNeeded);
    }
    let commit_oid = checkpoint
        .map(|(_, integration_oid)| integration_oid.clone())
        .unwrap_or_else(|| canonical_oid.to_owned());
    let seeddesk_has_work = checkpoint.is_some();

    let repo_integrations = if repositories_ready {
        shared
            .lock_state()?
            .persistent
            .integration
            .repositories
            .clone()
    } else {
        Vec::new()
    };
    let repositories = match build_repository_judge_targets(shared, &repo_integrations) {
        Ok(repositories) => repositories,
        Err(JudgeRunError::Retryable(detail)) => {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::JudgeDependencies,
                None,
                &commit_oid,
                &format!(
                    "Dependency approval check could not finish: {detail}. Connect to the network so the Merge Manager can retry, or withdraw the proposal."
                ),
            )?;
            return Ok(LandingProgress::Halted);
        }
        Err(JudgeRunError::UnidentifiedBuild) => unreachable!(),
    };

    let target = JudgeTreeTarget {
        commit_oid: commit_oid.clone(),
        seeddesk_has_work,
        repositories,
    };

    let judge_output = match run_dependency_judge(
        &shared.paths,
        #[cfg(test)]
        shared.dependency_judge.as_ref(),
        &target,
    ) {
        Ok(output) => output,
        Err(JudgeRunError::UnidentifiedBuild) => {
            shared.block(
                UNIDENTIFIED_BUILD_MESSAGE.to_owned(),
                "Run make run-fast, then Restart SeedDesk.".to_owned(),
            )?;
            return Ok(LandingProgress::Halted);
        }
        Err(JudgeRunError::Retryable(detail)) => {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::JudgeDependencies,
                None,
                &commit_oid,
                &format!(
                    "Dependency approval check could not finish: {detail}. Connect to the network so the Merge Manager can retry, or withdraw the proposal."
                ),
            )?;
            return Ok(LandingProgress::Halted);
        }
    };

    let (releases, refusals) = match evaluate_against_csvs(
        shared.paths.dependency_approvals_home.as_deref(),
        judge_output,
    ) {
        Ok(outcome) => outcome,
        Err(error) => {
            wait_for_retryable_operation(
                    shared,
                    RetryableOperationKind::JudgeDependencies,
                    None,
                    &commit_oid,
                    &format!(
                        "Dependency approval list could not be read: {error}. Fix or remove the unreadable file, or withdraw the proposal."
                    ),
                )?;
            return Ok(LandingProgress::Halted);
        }
    };

    if releases.is_empty() && refusals.is_empty() {
        let changed = {
            let mut state = shared.lock_state()?;
            state.dependency_verified_repositories.clear();
            for repo in &target.repositories {
                state.dependency_verified_repositories.insert((
                    commit_oid.clone(),
                    repo.name.clone(),
                    repo.oid.clone(),
                ));
            }
            set_dependency_approval_locked(shared, &mut state, None)?
        };
        if changed {
            shared.changed.notify_all();
        }
        return Ok(LandingProgress::NotNeeded);
    }

    let question = DependencyApprovalQuestion {
        commit_oid: commit_oid.clone(),
        repositories: target.repository_commits(),
        holding: true,
        releases,
        refusals,
        decline_operation_id: None,
    };
    let changed = {
        let mut state = shared.lock_state()?;
        // If canonical or integration changed while the judge ran, let the next
        // reconcile pass re-evaluate the new state rather than holding a stale OID.
        if state.persistent.integration.oid.as_deref() != Some(commit_oid.as_str()) {
            return Ok(LandingProgress::Progressed);
        }
        let phase_changed = shared.set_phase_locked(
            &mut state,
            ManagerPhase::ReadyToLand {
                integration_oid: commit_oid,
            },
        )?;
        let question_changed = set_dependency_approval_locked(shared, &mut state, Some(question))?;
        phase_changed || question_changed
    };
    if changed {
        shared.changed.notify_all();
    }
    Ok(LandingProgress::Halted)
}

/// Defense-in-depth check called inside `land_repositories` immediately before
/// fast-forwarding a co-developed asset repository's clone branch.
pub(super) fn ensure_repository_dependencies_approved(
    shared: &Shared,
    integration: &RepositoryIntegration,
    seeddesk_oid: &str,
) -> Result<LandingProgress> {
    let Some(repo_oid) = integration.oid.clone() else {
        return Ok(LandingProgress::NotNeeded);
    };
    {
        let state = shared.lock_state()?;
        if state.dependency_verified_repositories.contains(&(
            seeddesk_oid.to_owned(),
            integration.name.clone(),
            repo_oid.clone(),
        )) {
            return Ok(LandingProgress::NotNeeded);
        }
    }
    let repositories = match build_repository_judge_targets(
        shared,
        std::slice::from_ref(integration),
    ) {
        Ok(repositories) => repositories,
        Err(JudgeRunError::Retryable(detail)) => {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::JudgeDependencies,
                None,
                seeddesk_oid,
                &format!(
                    "Dependency approval check for {} could not finish: {detail}. Connect to the network so the Merge Manager can retry, or withdraw the proposal.",
                    integration.name
                ),
            )?;
            return Ok(LandingProgress::Halted);
        }
        Err(JudgeRunError::UnidentifiedBuild) => unreachable!(),
    };
    let target = JudgeTreeTarget {
        commit_oid: seeddesk_oid.to_owned(),
        seeddesk_has_work: false,
        repositories,
    };
    let judge_output = match run_dependency_judge(
        &shared.paths,
        #[cfg(test)]
        shared.dependency_judge.as_ref(),
        &target,
    ) {
        Ok(output) => output,
        Err(JudgeRunError::UnidentifiedBuild) => {
            shared.block(
                UNIDENTIFIED_BUILD_MESSAGE.to_owned(),
                "Run make run-fast, then Restart SeedDesk.".to_owned(),
            )?;
            return Ok(LandingProgress::Halted);
        }
        Err(JudgeRunError::Retryable(detail)) => {
            wait_for_retryable_operation(
                shared,
                RetryableOperationKind::JudgeDependencies,
                None,
                seeddesk_oid,
                &format!(
                    "Dependency approval check for {} could not finish: {detail}. Connect to the network so the Merge Manager can retry, or withdraw the proposal.",
                    integration.name
                ),
            )?;
            return Ok(LandingProgress::Halted);
        }
    };
    let (releases, refusals) = match evaluate_against_csvs(
        shared.paths.dependency_approvals_home.as_deref(),
        judge_output,
    ) {
        Ok(outcome) => outcome,
        Err(error) => {
            wait_for_retryable_operation(
                    shared,
                    RetryableOperationKind::JudgeDependencies,
                    None,
                    seeddesk_oid,
                    &format!(
                        "Dependency approval list could not be read: {error}. Fix or remove the unreadable file, or withdraw the proposal."
                    ),
                )?;
            return Ok(LandingProgress::Halted);
        }
    };
    if releases.is_empty() && refusals.is_empty() {
        return Ok(LandingProgress::NotNeeded);
    }
    let question = DependencyApprovalQuestion {
        commit_oid: seeddesk_oid.to_owned(),
        repositories: target.repository_commits(),
        holding: true,
        releases,
        refusals,
        decline_operation_id: None,
    };
    let changed = {
        let mut state = shared.lock_state()?;
        let phase_changed = shared.set_phase_locked(
            &mut state,
            ManagerPhase::ReadyToLand {
                integration_oid: seeddesk_oid.to_owned(),
            },
        )?;
        let question_changed = set_dependency_approval_locked(shared, &mut state, Some(question))?;
        phase_changed || question_changed
    };
    if changed {
        shared.changed.notify_all();
    }
    Ok(LandingProgress::Halted)
}

fn execute_early_dependency_judgement(
    paths: &ManagerPaths,
    state_arc: &Mutex<RuntimeState>,
    changed_arc: &Condvar,
    #[cfg(test)] hook: Option<&DependencyJudgeHook>,
    target: JudgeTreeTarget,
) {
    let expected_repos = target.repository_commits();
    let Ok(output) = run_dependency_judge(
        paths,
        #[cfg(test)]
        hook,
        &target,
    ) else {
        // Early judgement errors are deliberately ignored; landing decides.
        return;
    };
    let Ok((releases, refusals)) =
        evaluate_against_csvs(paths.dependency_approvals_home.as_deref(), output)
    else {
        return;
    };
    if releases.is_empty() && refusals.is_empty() {
        return;
    }
    let Ok(mut state) = state_arc.lock() else {
        return;
    };
    if state.shutdown
        || state.persistent.open_dependency_decline.is_some()
        || state.persistent.integration.oid.as_deref() != Some(target.commit_oid.as_str())
        || state
            .dependency_approval
            .as_ref()
            .is_some_and(|existing| existing.holding)
    {
        return;
    }
    let current_repos: Vec<RepositoryCommit> = state
        .persistent
        .integration
        .repositories
        .iter()
        .filter(|repo| repo.has_work())
        .filter_map(|repo| {
            repo.oid.as_ref().map(|oid| RepositoryCommit {
                name: repo.name.clone(),
                oid: oid.clone(),
            })
        })
        .collect();
    if current_repos != expected_repos {
        return;
    }
    let question = DependencyApprovalQuestion {
        commit_oid: target.commit_oid,
        repositories: expected_repos,
        holding: false,
        releases,
        refusals,
        decline_operation_id: None,
    };
    if state.dependency_approval.as_ref() == Some(&question) {
        return;
    }
    state.dependency_approval = Some(question.clone());
    let event = ManagerEvent {
        event_id: state.persistent.next_event_id,
        timestamp_unix_ms: unix_millis(),
        kind: ManagerEventKind::DependencyApprovalChanged {
            question: Some(Box::new(question)),
        },
    };
    if let Ok(record) = RecordedEvent::encode(&event) {
        state.persistent.next_event_id = state.persistent.next_event_id.saturating_add(1);
        state.events.push(record, &event.kind);
        let _ = atomic_write_json(&paths.state_path, &state.persistent);
        let _ = state.events.persist_newest(&paths.event_path);
    }
    drop(state);
    changed_arc.notify_all();
}

#[cfg(test)]
pub(super) fn run_early_dependency_judgement(shared: &Shared, target: JudgeTreeTarget) {
    execute_early_dependency_judgement(
        &shared.paths,
        &shared.state,
        &shared.changed,
        shared.dependency_judge.as_ref(),
        target,
    );
}

/// Non-blocking early judgement kicked off while the gate starts running so
/// the person sees the question immediately and can confirm while the gate
/// runs. Any error (e.g. network) is ignored; only landing's judgement holds.
pub(super) fn spawn_early_dependency_judgement(
    shared: &Shared,
    integration_oid: &str,
    repo_integrations: &[RepositoryIntegration],
    seeddesk_has_work: bool,
) {
    let Ok(repositories) = build_repository_judge_targets(shared, repo_integrations) else {
        return;
    };
    let target = JudgeTreeTarget {
        commit_oid: integration_oid.to_owned(),
        seeddesk_has_work,
        repositories,
    };
    let paths = shared.paths.clone();
    let state_arc = Arc::clone(&shared.state);
    let changed_arc = Arc::clone(&shared.changed);
    let active_workers = Arc::clone(&shared.early_dependency_judge_workers);
    #[cfg(test)]
    let hook = shared.dependency_judge.clone();

    if active_workers
        .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let spawned = thread::Builder::new()
        .name("mm-early-dependency-judge".to_owned())
        .spawn(move || {
            struct Guard(Arc<AtomicUsize>);
            impl Drop for Guard {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::AcqRel);
                }
            }
            let _guard = Guard(active_workers);
            execute_early_dependency_judgement(
                &paths,
                &state_arc,
                &changed_arc,
                #[cfg(test)]
                hook.as_ref(),
                target,
            );
        });
    if spawned.is_err() {
        shared
            .early_dependency_judge_workers
            .fetch_sub(1, Ordering::AcqRel);
    }
}

/// Keeps the crate standing table fresh while the manager runs (rebuilt at start at
/// STANDING_REFRESH_AT_START_DAYS old, then every STANDING_REFRESH_INTERVAL at
/// STANDING_REFRESH_AHEAD_DAYS old). Because sandboxed checks never rebuild it, keeping it young
/// avoids download waits during landing.
pub(super) fn standing_refresh_loop(shared: Arc<Shared>) {
    standing_refresh_loop_with_runner(&shared, run_standing_refresh);
}

/// [`standing_refresh_loop`] with the refresh itself given: `refresh` is
/// called with the age in days at which the table is due. One thread calls
/// it, so refreshes never overlap; the loop ends at shutdown.
pub(super) fn standing_refresh_loop_with_runner(
    shared: &Shared,
    mut refresh: impl FnMut(&Shared, u32),
) {
    let mut due = seeddesk_core::clock::behaviour();
    let mut days = STANDING_REFRESH_AT_START_DAYS;
    loop {
        let wait = (|| -> Result<bool> {
            let state = shared.lock_state()?;
            let (state, _) = seeddesk_wait::wait_condvar_until(
                &shared.changed,
                state,
                &|| {
                    let remaining =
                        due.saturating_duration_since(seeddesk_core::clock::behaviour());
                    (!remaining.is_zero()).then_some(remaining)
                },
                |state| state.shutdown || seeddesk_core::clock::behaviour() >= due,
            );
            Ok(state.shutdown)
        })();
        if !matches!(wait, Ok(false)) {
            return;
        }
        let started = seeddesk_core::clock::behaviour();
        refresh(shared, days);
        days = STANDING_REFRESH_AHEAD_DAYS;
        due = started + STANDING_REFRESH_INTERVAL;
    }
}

/// Run the running build's `crate_standing.py refresh-ahead --days {days}` as
/// background work. Its output is logged and any error ignored: the landing
/// judgement decides, rebuilding the table itself when it must.
fn run_standing_refresh(shared: &Shared, days: u32) {
    // Tests drive `standing_refresh_loop_with_runner` with their own refresh,
    // and a harness build never downloads crates.io's database dump.
    #[cfg(test)]
    {
        let _ = (shared, days);
    }
    #[cfg(not(test))]
    {
        if harness_validation_command().is_some() {
            return;
        }
        if let Err(error) = refresh_standing_ahead(shared, days) {
            eprintln!("The crate standing table could not be refreshed ahead: {error:#}");
        }
    }
}

#[cfg(not(test))]
fn refresh_standing_ahead(shared: &Shared, days: u32) -> Result<()> {
    let landing = extract_judge_scripts(
        &shared.paths.repository_root,
        &shared.paths.state_directory,
        build_id(),
    )
    .map_err(|error| match error {
        JudgeRunError::UnidentifiedBuild => anyhow!(UNIDENTIFIED_BUILD_MESSAGE),
        JudgeRunError::Retryable(detail) => anyhow!(detail),
    })?;
    let script = landing.with_file_name("crate_standing.py");
    let python = Path::new("/usr/bin/python3");
    // A controller this session cannot verify leaves the niceness below.
    let mut command = seeddesk_core::gate_priority::background_work_command(python)
        .unwrap_or_else(|_| Command::new(python));
    configure_parent_death(&mut command);
    minimal_judge_python_environment(&mut command, &script);
    command
        .arg("refresh-ahead")
        .arg("--days")
        .arg(days.to_string())
        .current_dir(&shared.paths.state_directory)
        .stdin(Stdio::null());
    seeddesk_core::gate_priority::configure_background_work_priority(&mut command)
        .context("set the background priority of the crate standing refresh")?;
    let output = run_supervised_capture(
        shared,
        &mut command,
        DEPENDENCY_JUDGE_TIMEOUT,
        "crate standing refresh",
    )?;
    for line in output.stderr.lines().chain(output.stdout.lines()) {
        eprintln!("Crate standing refresh: {line}");
    }
    if !output.status.success() {
        bail!("crate standing refresh exited with {}", output.status);
    }
    Ok(())
}

/// Handle `ManagerAction::ApproveDependencyRelease`.
#[allow(clippy::too_many_arguments)]
pub(super) fn approve_dependency_release(
    shared: &Shared,
    expected_commit_oid: &str,
    kind: DependencyApprovalKind,
    ecosystem: &str,
    name: &str,
    version: &str,
    sha256: &str,
    criteria: Option<&str>,
) -> Result<ActionResult> {
    let expected_commit_oid =
        normalize_commit_oid(&shared.paths.repository_root, expected_commit_oid)?;
    let chosen_criteria: Option<String> = {
        let state = shared.lock_state()?;
        let question = state
            .dependency_approval
            .as_ref()
            .ok_or_else(|| anyhow!("there is no open dependency approval question"))?;
        if question.commit_oid != expected_commit_oid {
            bail!(
                "dependency approval question is for {}, not requested commit {expected_commit_oid}",
                question.commit_oid
            );
        }
        let release = question
            .releases
            .iter()
            .find(|release| {
                release.kind == kind
                    && release.ecosystem == ecosystem
                    && release.name == name
                    && release.version == version
                    && release.sha256 == sha256
            })
            .ok_or_else(|| {
                anyhow!(
                    "release {name} {version} is not in the current dependency approval question"
                )
            })?;
        if !release.listed {
            bail!(
                "release {name} {version} is not listed in the candidate's exception or audit file and cannot be approved here"
            );
        }
        match kind {
            DependencyApprovalKind::YoungRelease => None,
            DependencyApprovalKind::UnestablishedCrate => {
                let selected = match criteria {
                    Some(given) if release.criteria.iter().any(|item| item == given) => {
                        given.to_owned()
                    }
                    Some(given) => {
                        bail!(
                            "criterion {given:?} is not declared for {name} {version} in audits.toml"
                        )
                    }
                    None => release.criteria.first().cloned().ok_or_else(|| {
                        anyhow!("no admitting criterion is declared for {name} {version}")
                    })?,
                };
                Some(selected)
            }
        }
    };

    let home = shared
        .paths
        .dependency_approvals_home
        .as_ref()
        .ok_or_else(|| anyhow!("dependency approval list is not configured on this computer"))?;
    let approved_at = local_iso8601_now();
    match kind {
        DependencyApprovalKind::YoungRelease => {
            append_young_release_approval(home, ecosystem, name, version, sha256, &approved_at)?;
        }
        DependencyApprovalKind::UnestablishedCrate => {
            let criterion = chosen_criteria
                .as_deref()
                .ok_or_else(|| anyhow!("unestablished crate approval requires a criterion"))?;
            append_unestablished_crate_approval(
                home,
                ecosystem,
                name,
                version,
                sha256,
                criterion,
                &approved_at,
            )?;
        }
    }

    let (all_cleared, retired_operation_id) = {
        let mut state = shared.lock_state()?;
        let mut retired_operation_id = None;
        let next_question = match state.dependency_approval.clone() {
            Some(mut question) if question.commit_oid == expected_commit_oid => {
                question.releases.retain(|release| {
                    !(release.kind == kind
                        && release.ecosystem == ecosystem
                        && release.name == name
                        && release.version == version
                        && release.sha256 == sha256)
                });
                if question.releases.is_empty() && question.refusals.is_empty() {
                    None
                } else {
                    Some(question)
                }
            }
            other => other,
        };
        if let Some(decline) = state.persistent.open_dependency_decline.as_mut() {
            if decline.commit_oid == expected_commit_oid {
                decline.releases.retain(|release| {
                    !(release.kind == kind
                        && release.ecosystem == ecosystem
                        && release.name == name
                        && release.version == version
                        && release.sha256 == sha256)
                });
            }
        }
        let all_cleared = next_question.is_none();
        if all_cleared {
            if let Some(decline) = state.persistent.open_dependency_decline.take() {
                if decline.commit_oid == expected_commit_oid {
                    retired_operation_id = Some(decline.operation_id.clone());
                    if let Ok(repair) =
                        find_repair_mut(&mut state.persistent.repairs, &decline.operation_id)
                    {
                        if repair.status == RepairStatus::AwaitingEdits {
                            repair.status = RepairStatus::Superseded;
                        }
                    }
                    shared.set_phase_locked(
                        &mut state,
                        ManagerPhase::ReadyToLand {
                            integration_oid: expected_commit_oid.clone(),
                        },
                    )?;
                }
            } else if state.persistent.open_dependency_decline.is_some() {
                shared.persist_locked(&state)?;
            }
        } else if state.persistent.open_dependency_decline.is_some() {
            shared.persist_locked(&state)?;
        }
        set_dependency_approval_locked(shared, &mut state, next_question)?;
        (all_cleared, retired_operation_id)
    };
    shared.changed.notify_all();
    if all_cleared {
        shared.wake("all required dependency releases approved")?;
    }
    let message = if retired_operation_id.is_some() {
        format!(
            "approved {name} {version}; all required dependency releases are confirmed and the declined landing will proceed"
        )
    } else if all_cleared {
        format!("approved {name} {version}; all required dependency releases are confirmed")
    } else {
        format!("approved {name} {version}; remaining dependency releases still await confirmation")
    };
    Ok((None, retired_operation_id, message))
}

pub(super) fn decline_dependency_landing(
    shared: &Shared,
    expected_commit_oid: &str,
) -> Result<ActionResult> {
    let expected_commit_oid =
        normalize_commit_oid(&shared.paths.repository_root, expected_commit_oid)?;
    let (proposal_id, operation_id, message) = {
        let mut state = shared.lock_state()?;
        let question = state
            .dependency_approval
            .clone()
            .ok_or_else(|| anyhow!("there is no open dependency approval question to decline"))?;
        if question.commit_oid != expected_commit_oid {
            bail!(
                "dependency approval question is for {}, not requested commit {expected_commit_oid}",
                question.commit_oid
            );
        }
        if let Some(existing) = &state.persistent.open_dependency_decline {
            if existing.commit_oid == expected_commit_oid {
                return Ok((
                    None,
                    Some(existing.operation_id.clone()),
                    "this landing was already declined; use its repair chat or approve the releases in the Merge Manager".to_owned(),
                ));
            }
        }
        if let ManagerPhase::Validating { oid, attempt, .. } = &state.persistent.phase {
            if oid == &expected_commit_oid {
                state.cancel_validation = Some(ValidationRun {
                    oid: oid.clone(),
                    attempt: *attempt,
                });
                state.pending_dependency_decline = Some(expected_commit_oid.clone());
                drop(state);
                shared.changed.notify_all();
                shared.supervision.notify();
                return Ok((
                    None,
                    None,
                    "stopping the running gate and opening a repair chat for the declined landing"
                        .to_owned(),
                ));
            }
        }
        register_declined_dependency_landing_locked(shared, &mut state, question)?
    };
    shared.changed.notify_all();
    Ok((proposal_id, Some(operation_id), message))
}

/// Construct a dedicated repair record for a declined dependency landing (never
/// via `register_validation_failure`), persist `open_dependency_decline`, and
/// transition into `RepairingInChat` with `instruction_id = None`.
pub(super) fn register_declined_dependency_landing_locked(
    shared: &Shared,
    state: &mut RuntimeState,
    mut question: DependencyApprovalQuestion,
) -> Result<(Option<String>, String, String)> {
    let owner = state
        .persistent
        .proposals
        .iter()
        .rev()
        .find(|proposal| matches!(proposal.status, ProposalStatus::Integrated { .. }))
        .cloned();
    let owner_id = owner.as_ref().map(|proposal| proposal.proposal_id.clone());
    let (backend, model) = match &owner {
        Some(owner) => (owner.backend, owner.model),
        None => (
            RecordedRepairBackend::Claude,
            RepairModel::LegacyUnspecified,
        ),
    };
    let operation_id = Uuid::new_v4().to_string();
    let repositories = integrated_repair_repositories(&state.persistent);
    let record = RepairRecord {
        operation_id: operation_id.clone(),
        operation: GitOperationKind::DeclinedDependencyLanding,
        proposal_id: owner_id.clone(),
        backend,
        model,
        exhausted_terminal_models: Vec::new(),
        unknown_usage_terminal_failures: Vec::new(),
        clean_validation_retry: false,
        before_oid: question.commit_oid.clone(),
        target_oid: question.commit_oid.clone(),
        resulting_oid: None,
        status: RepairStatus::AwaitingEdits,
        attempt: 0,
        returned_results: 0,
        failure: None,
        created_unix_ms: unix_millis(),
        repair_chat: None,
        instruction_id: None,
        notice: None,
        repositories,
    };
    let protected = state.persistent.stable_repair_authorization.clone();
    make_repair_room(
        &shared.paths.archive_path,
        &mut state.persistent.repairs,
        protected.as_deref(),
    )?;
    state.persistent.repairs.push(record);
    state.persistent.open_dependency_decline = Some(OpenDependencyDecline {
        operation_id: operation_id.clone(),
        commit_oid: question.commit_oid.clone(),
        repositories: question.repositories.clone(),
        releases: question.releases.clone(),
        refusals: question.refusals.clone(),
    });
    question.holding = true;
    question.decline_operation_id = Some(operation_id.clone());
    state.pending_dependency_decline = None;
    set_repair_chat_phase_locked(shared, state, &operation_id)?;
    shared.record_event_locked(
        state,
        ManagerEventKind::GitOperationStarted {
            operation_id: operation_id.clone(),
            operation: GitOperationKind::DeclinedDependencyLanding,
            before_oid: question.commit_oid.clone(),
            target_oid: question.commit_oid.clone(),
        },
    )?;
    set_dependency_approval_locked(shared, state, Some(question))?;
    Ok((
        owner_id,
        operation_id,
        "declined landing; open the repair chat to change the commit, or approve each release in the Merge Manager".to_owned(),
    ))
}

pub(super) fn restored_dependency_approval_from_decline(
    persistent: &PersistentState,
) -> Option<DependencyApprovalQuestion> {
    let decline = persistent.open_dependency_decline.as_ref()?;
    let active = matches!(
        &persistent.phase,
        ManagerPhase::RepairingInChat {
            operation_id,
            operation: GitOperationKind::DeclinedDependencyLanding,
            ..
        } if operation_id == &decline.operation_id
    );
    if !active {
        return None;
    }
    Some(DependencyApprovalQuestion {
        commit_oid: decline.commit_oid.clone(),
        repositories: decline.repositories.clone(),
        holding: true,
        releases: decline.releases.clone(),
        refusals: decline.refusals.clone(),
        decline_operation_id: Some(decline.operation_id.clone()),
    })
}
