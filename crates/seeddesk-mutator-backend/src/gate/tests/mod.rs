use super::artifacts::canonical::read_baseline_repository_catalog_with_timeout;
use super::broker::operation::broker_make_arguments;
use super::*;
use crate::tests_prelude::*;
use seeddesk_core::desktop_protocol::RepositoryCatalog;
use seeddesk_core::repository_apps::{
    APP_PREVIEW_BUILD_CATALOGS_RELATIVE, APP_PREVIEW_CATALOG_RELATIVE,
};
use std::io::Read;

mod broker;
mod canonical;
mod fresh_install;
mod live;
mod preview;
mod process;
mod protocol;
mod publication;
mod receipts;

mod timing;

pub(super) use crate::gate::await_gate_activity;
pub(super) use crate::test_git::{git_head, write_repo_file};

pub(super) const TEST_CREDENTIAL: &str = "0123456789abcdef0123456789abcdef";
pub(super) const WRONG_CREDENTIAL: &str = "11111111111111111111111111111111";

/// Opens the stand-in gate's FIFO `path` once it exists and its reader
/// waits on it, and hands it `release`: what the stand-in waits for instead
/// of looking for a file on a timer.
#[track_caller]
pub(super) fn release_stand_in_gate(path: &std::path::Path, release: &str) {
    use std::io::Write;
    let mut fifo = std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap_or_else(|error| panic!("open {}: {error}", path.display()));
    fifo.write_all(release.as_bytes()).unwrap();
}

#[track_caller]
pub(super) fn write_file_with_mode(path: &Path, content: impl AsRef<[u8]>, mode: u32) {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).unwrap();
    }
    seeddesk_atomic_file::write(path, content.as_ref()).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[track_caller]
pub(super) fn write_executable_script(path: &Path, body: &str) {
    write_file_with_mode(path, body, 0o755);
}

#[track_caller]
pub(super) fn commit_repo_file(
    checkout: &Path,
    relative: &str,
    contents: impl AsRef<[u8]>,
    message: &str,
) -> String {
    write_repo_file(checkout, relative, contents);
    run_git(checkout, &["add", relative]);
    run_git(checkout, &["commit", "-q", "-m", message]);
    git_head(checkout)
}

#[track_caller]
pub(super) fn write_fixture_app_manifest(checkout: &Path, id: &str, contents: &str) {
    write_repo_file(
        checkout,
        &format!("apps/{id}/{}", seeddesk_core::repository_apps::APP_MANIFEST),
        contents,
    );
}

#[track_caller]
pub(super) fn install_fake_gate_script(
    repository: &Path,
    script_name: &str,
    script_body: &str,
    makefile: &str,
    commit_message: &str,
) {
    let body = script_body.replace(
        "CATALOG_SCHEMA",
        &seeddesk_core::desktop_protocol::REPOSITORY_CATALOG_SCHEMA.to_string(),
    );
    write_executable_script(&repository.join(script_name), &body);
    seeddesk_atomic_file::write(repository.join("Makefile"), makefile).unwrap();
    run_git(repository, &["add", "Makefile", script_name]);
    run_git(repository, &["commit", "-q", "-m", commit_message]);
}

#[track_caller]
pub(super) fn commit_example_app_change(workspace: &ChatWorkspace) -> String {
    commit_repo_file(
        &workspace.path,
        "apps/example-app/src/main.rs",
        "fn main() {}\n",
        "app gate change",
    )
}

#[track_caller]
pub(super) fn assert_broker_request_round_trips(requested: &AuthenticatedBuildRequest) -> Vec<u8> {
    let wire = build_broker_request_for(TEST_CREDENTIAL, requested);
    assert_eq!(
        authenticate_build_broker_request(&wire, TEST_CREDENTIAL),
        Some(requested.clone())
    );
    assert!(authenticate_build_broker_request(&wire, WRONG_CREDENTIAL).is_none());
    wire
}

#[track_caller]
pub(super) fn send_broker_wire(
    broker: &ChatBuildBroker,
    wire: &[u8],
    read_timeout: Option<Duration>,
) -> UnixStream {
    let mut stream = UnixStream::connect(&broker.access().socket_path).unwrap();
    if let Some(timeout) = read_timeout {
        stream.set_read_timeout(Some(timeout)).unwrap();
    }
    stream.write_all(wire).unwrap();
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    stream
}

#[track_caller]
pub(super) fn send_broker_request(
    broker: &ChatBuildBroker,
    kind: BuildRequestKind,
    read_timeout: Option<Duration>,
) -> UnixStream {
    let wire = build_broker_request(&broker.access().credential, kind);
    send_broker_wire(broker, &wire, read_timeout)
}

#[track_caller]
pub(super) fn request_park_adoption(
    inspector: &Arc<crate::gate::GateInspector>,
    attempt: &str,
    deadline: Instant,
) -> (
    crate::parking::ParkRequest,
    thread::JoinHandle<crate::vm_bridge::VmPortalReply>,
) {
    let caller = Arc::clone(inspector);
    let requested = attempt.to_owned();
    let tool = thread::spawn(move || caller.park(&requested));
    let mut request = None;
    await_gate_activity(
        deadline,
        || {
            request = inspector.take_park_request();
            request.is_some()
        },
        || "the park request never arrived".to_owned(),
    );
    (request.unwrap(), tool)
}

#[track_caller]
pub(super) fn spawn_broker_client(
    broker: &ChatBuildBroker,
    requested: AuthenticatedBuildRequest,
) -> thread::JoinHandle<(i32, Vec<u8>, Vec<u8>)> {
    let barrier = Arc::new(Barrier::new(2));
    let access = broker.access().clone();
    let client_barrier = Arc::clone(&barrier);
    let client = thread::spawn(move || run_test_broker_request(access, client_barrier, &requested));
    barrier.wait();
    client
}

#[track_caller]
pub(super) fn run_broker_request(
    broker: &ChatBuildBroker,
    requested: AuthenticatedBuildRequest,
) -> (i32, Vec<u8>, Vec<u8>) {
    spawn_broker_client(broker, requested).join().unwrap()
}

#[track_caller]
pub(super) fn run_broker_acceptance(broker: &ChatBuildBroker) -> (i32, Vec<u8>, Vec<u8>) {
    run_broker_request(
        broker,
        AuthenticatedBuildRequest::plain(BuildRequestKind::Acceptance),
    )
}

#[track_caller]
pub(super) fn assert_broker_success(raw_status: i32, stdout: &[u8], stderr: &[u8]) {
    assert!(
        std::process::ExitStatus::from_raw(raw_status).success(),
        "stdout={:?}; stderr={:?}",
        String::from_utf8_lossy(stdout),
        String::from_utf8_lossy(stderr)
    );
}

#[track_caller]
pub(super) fn assert_no_broker_acceptance(broker: &ChatBuildBroker, workspace: &ChatWorkspace) {
    let state = broker.build_state();
    assert!(state.attestation.is_none());
    assert!(state.protected_artifacts.is_none());
    assert!(state.lab_bundle.is_none());
    assert!(!workspace.build_proof_path.exists());
}

#[track_caller]
pub(super) fn wait_broker_idle_with(
    broker: &ChatBuildBroker,
    deadline: Instant,
    what: impl Fn() -> String,
) {
    await_gate_activity(deadline, || !broker.build_in_progress(), what);
}

#[track_caller]
pub(super) fn wait_broker_idle(broker: &ChatBuildBroker, context: &str) {
    wait_broker_idle_with(broker, test_deadline(TEST_LOADED_PROCESS_DEADLINE), || {
        context.to_owned()
    });
}

#[track_caller]
pub(super) fn read_gate_log(workspace: &ChatWorkspace, attempt: &str) -> String {
    let shared = shared_seeddesk_state_directory(&workspace.common_git_directory).unwrap();
    fs::read_to_string(
        shared
            .join(GATE_LOG_DIRECTORY_NAME)
            .join(gate_log_name(&workspace.identity, attempt)),
    )
    .unwrap()
}

#[track_caller]
pub(super) fn parse_gate_log_marker(line: &str, marker: &str) -> serde_json::Value {
    serde_json::from_str(line.strip_prefix(&format!("{marker} ")).unwrap()).unwrap()
}

#[track_caller]
pub(super) fn read_gate_log_footer(log: &str, context: &str) -> serde_json::Value {
    log.lines()
        .last()
        .and_then(|line| line.strip_prefix(&format!("{GATE_LOG_FOOTER_MARKER} ")))
        .map(|footer| serde_json::from_str::<serde_json::Value>(footer).unwrap())
        .unwrap_or_else(|| panic!("{context}: the log was not closed: {log}"))
}

#[track_caller]
pub(super) fn assert_merge_parents(checkout: &Path, first: &str, second: &str) {
    let parents = test_git_stdout(checkout, &["rev-parse", "HEAD^1", "HEAD^2"]).unwrap();
    assert_eq!(
        parents.split_whitespace().collect::<Vec<_>>(),
        [first, second]
    );
}

#[track_caller]
pub(super) fn read_latest_broker_timing(workspace: &ChatWorkspace) -> serde_json::Value {
    serde_json::from_slice(
        &fs::read(
            workspace
                .path
                .join(".artifacts/build-timings/latest-broker.json"),
        )
        .unwrap(),
    )
    .unwrap()
}

#[track_caller]
pub(super) fn assert_cancelled_broker_timing(workspace: &ChatWorkspace) -> serde_json::Value {
    let timing = read_latest_broker_timing(workspace);
    assert_eq!(timing["outcome"], "cancelled");
    assert_eq!(
        timing["stages"]["sandbox_execution"]["outcome"],
        "cancelled"
    );
    assert_eq!(timing["stages"]["proof_persistence"]["outcome"], "skipped");
    assert!(timing["stages"].get("duration_history").is_none());
    timing
}
