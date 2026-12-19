//! Shared fixtures, workspace builders, and sandbox assertion helpers for
//! `workspace/tests/*`.

use super::super::*;
use crate::test_git::{git_head, git_in};
use crate::tests_prelude::*;
use crate::workspace::storage::WorktreeGrowthProjection;

pub(in crate::workspace) const ALL_BUILD_SANDBOX_RESOURCES: [BuildSandboxResources; 8] = [
    BuildSandboxResources::AUTHORITATIVE_GATE,
    BuildSandboxResources::FLAKE_GATE,
    BuildSandboxResources::VM_LAB_BUILD,
    BuildSandboxResources::VM_DIAGNOSTIC,
    BuildSandboxResources::FRESH_INSTALL_DIAGNOSTIC,
    BuildSandboxResources::DIAGNOSTIC_CLEANUP,
    BuildSandboxResources::FULL_REPOSITORY_DIAGNOSTIC,
    BuildSandboxResources::FOCUSED_COMMAND,
];

pub(in crate::workspace) struct ReapChildOnDrop(pub std::process::Child);

impl Drop for ReapChildOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[track_caller]
pub(in crate::workspace) fn write_file(path: impl AsRef<Path>, content: impl AsRef<[u8]>) {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).unwrap();
        }
    }
    seeddesk_atomic_file::write(path, content.as_ref()).unwrap();
}

#[track_caller]
pub(in crate::workspace) fn write_executable(
    path: impl AsRef<Path>,
    mode: u32,
    content: impl AsRef<[u8]>,
) {
    let path = path.as_ref();
    write_file(path, content);
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[track_caller]
pub(in crate::workspace) fn make_fifo(path: &Path) {
    let fifo = CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
}

#[track_caller]
pub(in crate::workspace) fn sorted_entry_names(directory: &Path) -> Vec<String> {
    let mut entries = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    entries.sort();
    entries
}

#[track_caller]
pub(in crate::workspace) fn file_inode(path: &Path) -> (u64, u64) {
    let metadata = fs::symlink_metadata(path).unwrap();
    (metadata.dev(), metadata.ino())
}

#[track_caller]
pub(in crate::workspace) fn create_workspace(chat_id: u64) -> (TempDir, PathBuf, ChatWorkspace) {
    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, chat_id).unwrap();
    (temporary, repository, workspace)
}

#[track_caller]
pub(in crate::workspace) fn workspace_chat(repository: &Path, chat_id: u64) -> ChatWorkspace {
    let head = git_head(repository);
    ChatWorkspace::create_workspace_with_identity(
        repository,
        chat_id,
        &uuid::Uuid::new_v4().simple().to_string(),
        "main",
        &head,
        None,
    )
    .unwrap()
}

#[track_caller]
pub(in crate::workspace) fn opened_workspace_chat(
    repository: &Path,
    chat_id: u64,
) -> ChatWorkspace {
    let head = git_head(repository);
    workspace_chat(repository, chat_id)
        .open_worktree_at(&head, "main", &head)
        .unwrap()
}

#[track_caller]
pub(in crate::workspace) fn shared_state(workspace: &ChatWorkspace) -> PathBuf {
    shared_seeddesk_state_directory(&workspace.common_git_directory).unwrap()
}

pub(in crate::workspace) fn attach_workspace(
    repository: &Path,
    ws: &ChatWorkspace,
) -> Result<ChatWorkspace> {
    ChatWorkspace::attach(
        repository,
        &ws.identity,
        &ws.path,
        &ws.branch,
        &ws.base_branch,
        &ws.base_oid,
    )
}

pub(in crate::workspace) fn attach_or_recreate_workspace(
    repository: &Path,
    ws: &ChatWorkspace,
) -> Result<ChatWorkspace> {
    ChatWorkspace::attach_or_recreate(
        repository,
        &ws.identity,
        &ws.path,
        &ws.branch,
        &ws.base_branch,
        &ws.base_oid,
    )
}

pub(in crate::workspace) fn materialize_planned(
    repository: &Path,
    identity: &str,
    plan: &PlannedChatWorkspace,
    allow_materialize: bool,
) -> Result<ChatWorkspace> {
    ChatWorkspace::attach_recreate_or_materialize(
        repository,
        identity,
        &plan.path,
        &plan.branch,
        &plan.base_branch,
        &plan.base_oid,
        allow_materialize,
    )
}

#[track_caller]
pub(in crate::workspace) fn remove_archived_at(
    store: &ChatStore,
    repository: &Path,
    ws: &ChatWorkspace,
    path: &Path,
) -> Result<bool> {
    let quiescence = store
        .claim_chat_quiescence(&ws.identity)
        .unwrap()
        .expect("archived test chat is quiescent");
    let lifecycle = store
        .claim_workspace_lifecycle(&ws.identity, CrossProcessLockPurpose::WorkspaceRemoval)
        .unwrap()
        .expect("archived test chat owns its lifecycle");
    remove_archived_chat_workspace(ArchivedWorkspaceRemoval {
        canonical_root: repository,
        identity: &ws.identity,
        path,
        branch: &ws.branch,
        base_branch: &ws.base_branch,
        base_oid: &ws.base_oid,
        worktrees_on_demand: ws.layout == WorkspaceLayout::Workspace,
        process_exclusion: &quiescence._processes,
        lifecycle: &lifecycle,
    })
}

#[track_caller]
pub(in crate::workspace) fn remove_archived_directory(
    store: &ChatStore,
    repository: &Path,
    ws: &ChatWorkspace,
) -> Result<bool> {
    remove_archived_at(store, repository, ws, &ws.directory)
}

pub(in crate::workspace) fn seeddesk_worktree_record(
    start: &str,
    base: &str,
    opened: bool,
) -> ChatWorktreeRecord {
    ChatWorktreeRecord {
        repository: SEEDDESK_REPOSITORY_NAME.to_owned(),
        start_oid: start.to_owned(),
        base_branch: "main".to_owned(),
        base_oid: base.to_owned(),
        opened,
    }
}

#[track_caller]
pub(in crate::workspace) fn worktree_is_registered(repository: &Path, worktree: &Path) -> bool {
    git_in(repository, &["worktree", "list", "--porcelain"])
        .lines()
        .any(|line| line.strip_prefix("worktree ") == worktree.to_str())
}

/// Construct a standard `TranscriptRecord::Created` for `CodexSol` workspace tests.
#[allow(clippy::too_many_arguments)]
pub(in crate::workspace) fn created_record(
    uuid: &str,
    chat: u64,
    branch: String,
    worktree: PathBuf,
    base_branch: String,
    base_oid: String,
    workspace_deferred: bool,
    worktrees_on_demand: bool,
    created_unix_ms: u64,
) -> TranscriptRecord {
    TranscriptRecord::Created {
        schema: CHAT_LOG_SCHEMA,
        uuid: uuid.to_owned(),
        chat,
        agent: Some(ChatAgent::chosen(AgentModel::CodexSol)),
        backend: None,
        model: None,
        branch,
        worktree,
        base_branch,
        base_oid,
        workspace_deferred,
        worktrees_on_demand,
        created_unix_ms,
        repair: None,
        duplicated_from: None,
        duplicated_messages: None,
        duplicate_request_id: None,
    }
}

pub(in crate::workspace) fn deferred_created_record(
    identity: &str,
    chat: u64,
    worktree: PathBuf,
    created_unix_ms: u64,
) -> TranscriptRecord {
    created_record(
        identity,
        chat,
        format!("mutator/{identity}/chat-{chat}"),
        worktree,
        "main".to_owned(),
        "0".repeat(40),
        true,
        false,
        created_unix_ms,
    )
}

pub(in crate::workspace) fn created_record_for_plan(
    identity: &str,
    chat: u64,
    plan: &PlannedChatWorkspace,
    worktrees_on_demand: bool,
    created_unix_ms: u64,
) -> TranscriptRecord {
    created_record(
        identity,
        chat,
        plan.branch.clone(),
        plan.path.clone(),
        plan.base_branch.clone(),
        plan.base_oid.clone(),
        true,
        worktrees_on_demand,
        created_unix_ms,
    )
}

pub(in crate::workspace) struct AlternativeStorage {
    pub base: PathBuf,
    pub storage: PathBuf,
    pub default_base: PathBuf,
    pub bases: Vec<PathBuf>,
    pub settings: MutatorSettingsStore,
}

#[track_caller]
pub(in crate::workspace) fn add_alternative_storage(
    repository: &Path,
    root: &Path,
    name: &str,
) -> AlternativeStorage {
    let canonical = fs::canonicalize(repository).unwrap();
    let default_base = canonical.parent().unwrap().to_path_buf();
    let alternative = root.join(name);
    fs::create_dir(&alternative).unwrap();
    let settings = MutatorSettingsStore::open(repository).unwrap();
    let bases = settings.add_worktree_storage_base(&alternative).unwrap();
    let repository_name = canonical.file_name().unwrap().to_str().unwrap();
    let storage = worktree_storage_path_at_base(&bases[0], repository_name);
    AlternativeStorage {
        base: bases[0].clone(),
        storage,
        default_base,
        bases,
        settings,
    }
}

pub(in crate::workspace) fn growth_projection(
    storage: &Path,
    filesystem_device: Option<u64>,
    growth_bytes: u64,
) -> WorktreeGrowthProjection {
    WorktreeGrowthProjection {
        storage: storage.to_path_buf(),
        filesystem_device,
        growth_bytes,
    }
}

#[track_caller]
pub(in crate::workspace) fn build_helper_true_cmd(
    workspace: &ChatWorkspace,
    chat_id: u64,
    resources: BuildSandboxResources,
) -> crate::gate::SandboxCommand {
    workspace
        .sandboxed_build_helper_command_inner(
            Path::new("/usr/bin/true"),
            &[],
            chat_id,
            resources,
            None,
            None,
        )
        .unwrap()
}

#[track_caller]
pub(in crate::workspace) fn agent_true_cmd(
    workspace: &ChatWorkspace,
    chat_id: u64,
    broker: &ChatBuildBroker,
) -> crate::gate::SandboxCommand {
    workspace
        .sandboxed_agent_command(
            Path::new("/usr/bin/true"),
            &[],
            chat_id,
            AgentModel::first_offered(crate::agents::Backend::Codex),
            broker.access(),
            None,
        )
        .unwrap()
}

/// Bubblewrap 0.9.0 option table; keep in sync with SDScheduler's
/// testJobSandboxBindsBelowTheCheckoutOnlyOverCheckedFolders.
#[track_caller]
pub(in crate::workspace) fn mount_destinations(arguments: &[OsString]) -> Vec<(String, PathBuf)> {
    let start = arguments
        .iter()
        .position(|argument| argument == "/usr/bin/bwrap")
        .map_or(0, |index| index + 1);
    let mut places = Vec::new();
    let mut index = start;
    while let Some(option) = arguments.get(index) {
        let option = option.to_str().unwrap_or_default();
        if option == "--" {
            break;
        }
        // (values, whether the last value is a place)
        let (values, place) = match option {
            "--remount-ro" | "--proc" | "--dev" | "--tmpfs" | "--mqueue" | "--dir"
            | "--lock-file" => (1, true),
            "--bind" | "--bind-try" | "--dev-bind" | "--dev-bind-try" | "--ro-bind"
            | "--ro-bind-try" | "--bind-fd" | "--ro-bind-fd" | "--file" | "--bind-data"
            | "--ro-bind-data" | "--symlink" | "--chmod" => (2, true),
            "--setenv" => (2, false),
            "--args" | "--argv0" | "--userns" | "--userns2" | "--pidns" | "--uid" | "--gid"
            | "--hostname" | "--chdir" | "--unsetenv" | "--sync-fd" | "--perms" | "--size"
            | "--seccomp" | "--add-seccomp-fd" | "--exec-label" | "--file-label" | "--block-fd"
            | "--userns-block-fd" | "--info-fd" | "--json-status-fd" | "--cap-add"
            | "--cap-drop" => (1, false),
            "--unshare-user"
            | "--unshare-user-try"
            | "--unshare-ipc"
            | "--unshare-pid"
            | "--unshare-net"
            | "--unshare-uts"
            | "--unshare-cgroup"
            | "--unshare-cgroup-try"
            | "--unshare-all"
            | "--share-net"
            | "--disable-userns"
            | "--assert-userns-disabled"
            | "--clearenv"
            | "--new-session"
            | "--die-with-parent"
            | "--as-pid-1" => (0, false),
            unknown => panic!("Bubblewrap option {unknown:?} is missing from the walker's table"),
        };
        assert!(
            index + values < arguments.len(),
            "Bubblewrap option {option} is incomplete"
        );
        if place {
            places.push((option.to_owned(), PathBuf::from(&arguments[index + values])));
        }
        index += 1 + values;
    }
    places
}

pub(in crate::workspace) fn cmd_args(command: &Command) -> Vec<OsString> {
    command.get_args().map(ToOwned::to_owned).collect()
}

pub(in crate::workspace) fn cmd_env(command: &Command, name: &str) -> Option<OsString> {
    command
        .get_envs()
        .find(|(variable, _)| *variable == OsStr::new(name))
        .and_then(|(_, value)| value.map(ToOwned::to_owned))
}

pub(in crate::workspace) fn cmd_env_entry(
    command: &Command,
    name: &str,
) -> Option<Option<OsString>> {
    command
        .get_envs()
        .find(|(variable, _)| *variable == OsStr::new(name))
        .map(|(_, value)| value.map(ToOwned::to_owned))
}

pub(in crate::workspace) fn cmd_has_arg(command: &Command, value: impl AsRef<OsStr>) -> bool {
    let value = value.as_ref();
    command.get_args().any(|arg| arg == value)
}

pub(in crate::workspace) fn cmd_has_bind(command: &Command, flag: &str, path: &Path) -> bool {
    cmd_args(command)
        .windows(3)
        .any(|w| w[0] == OsStr::new(flag) && w[1] == path.as_os_str() && w[2] == path.as_os_str())
}

pub(in crate::workspace) fn cmd_has_bind_source(
    command: &Command,
    flag: &str,
    path: &Path,
) -> bool {
    cmd_args(command)
        .windows(3)
        .any(|w| w[0] == OsStr::new(flag) && w[1] == path.as_os_str())
}

pub(in crate::workspace) fn cmd_has_tmpfs(command: &Command, path: &Path) -> bool {
    cmd_args(command)
        .windows(2)
        .any(|w| w[0] == OsStr::new("--tmpfs") && w[1] == path.as_os_str())
}

#[track_caller]
pub(in crate::workspace) fn assert_sandbox_test(
    workspace: &ChatWorkspace,
    flag: &str,
    path: &Path,
    expected: bool,
    reason: &str,
) {
    let path_str = path.to_str().unwrap();
    let passed = if expected {
        run_sandboxed_until_success(workspace, "/usr/bin/test", &[flag, path_str])
    } else {
        !run_sandboxed(workspace, "/usr/bin/test", &[flag, path_str])
    };
    if !passed {
        if reason.is_empty() {
            let outcome = if expected { "succeed" } else { "fail" };
            panic!(
                "expected sandbox `test {flag} {}` to {outcome}",
                path.display()
            );
        } else {
            panic!("{reason}: {}", path.display());
        }
    }
}

/// Run a sandbox probe returning `SANDBOX_PROBE_TRUE_EXIT` / `SANDBOX_PROBE_FALSE_EXIT`
/// under `retry_sandbox_probe`. When `retry_false` is true, a false exit is reported as
/// an error carrying stderr so `set -x` traces survive retries and timeouts.
#[track_caller]
pub(in crate::workspace) fn run_sandbox_exit_probe(
    retry_false: bool,
    label: &str,
    mut run: impl FnMut() -> Result<std::process::Output>,
) -> bool {
    retry_sandbox_probe(retry_false, || {
        let output = run()?;
        match output.status.code() {
            Some(SANDBOX_PROBE_TRUE_EXIT) => Ok(true),
            Some(SANDBOX_PROBE_FALSE_EXIT) if retry_false => bail!(
                "{label} probe failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ),
            Some(SANDBOX_PROBE_FALSE_EXIT) => Ok(false),
            _ => bail!(
                "{label} did not launch: {}",
                String::from_utf8_lossy(&output.stderr)
            ),
        }
    })
    .unwrap()
}
