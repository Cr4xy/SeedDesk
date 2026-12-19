//! Exchange real wire messages with the candidate generation, including the
//! hello sent by brokers predating canonical connection identity.

use seeddesk_core::desktop_protocol::{
    ApplicationValue, DesktopResponse, DESKTOP_API_VERSION, DESKTOP_STATE_SCHEMA,
};
use serde::Deserialize;
use std::{
    io::{Read, Seek, Write},
    os::unix::process::CommandExt,
    process::{Child, Command, Stdio},
    time::Duration,
};

struct Generation(Child);

impl Drop for Generation {
    fn drop(&mut self) {
        let group = self.0.id() as libc::pid_t;
        // Stop the whole owned process group, including any future helpers. Stop the owned group and reap the direct
        // child on success or unwind. Keep that child unreaped until here so
        // its PID pins the process-group identity through this signal. The
        // common test process supervisor owns
        // orphan adoption; a libtest thread must not change that process-wide
        // boundary or intercept another test's descendants.
        unsafe { libc::kill(-group, libc::SIGKILL) };
        let _ = self.0.wait();
    }
}

fn exchange(api_version: u32, requests: &[serde_json::Value]) -> String {
    let home = tempfile::tempdir().unwrap();
    let identity = home.path().join("fixture-os-release");
    // The protocol does not require a supported distribution. This fixture
    // keeps unrelated warning workers away from the real host identity.
    seeddesk_atomic_file::write(&identity, b"ID=protocol-fixture\n").unwrap();
    let mut input = tempfile::tempfile().unwrap();
    writeln!(
        input,
        "{}",
        serde_json::json!({
            "request": "hello",
            "api_version": api_version,
            "session_home": home.path(),
            "session_user": "protocol-test",
        })
    )
    .unwrap();
    for request in requests {
        writeln!(input, "{request}").unwrap();
    }
    input.rewind().unwrap();
    // Files avoid pipe-capacity deadlocks. EOF follows Hello: no canonical
    // state has been supplied when the candidate makes this decision.
    let mut output = tempfile::tempfile().unwrap();
    let mut errors = tempfile::tempfile().unwrap();
    let generation = Generation(
        Command::new(env!("CARGO_BIN_EXE_seeddesk-desktop"))
            .env("SEEDDESK_TEST_FIXTURE_IDENTITIES", "1")
            .env(seeddesk_core::host_profiles::TEST_OS_RELEASE_ENV, &identity)
            .env("HOME", home.path())
            .env("XDG_CONFIG_HOME", home.path().join("config"))
            .env("XDG_STATE_HOME", home.path().join("state"))
            .stdin(Stdio::from(input))
            .stdout(Stdio::from(output.try_clone().unwrap()))
            .stderr(Stdio::from(errors.try_clone().unwrap()))
            .process_group(0)
            .spawn()
            .unwrap(),
    );
    let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(30));
    // Read exit status without reaping so Drop still owns the process group.
    let exited = seeddesk_wait::Process::of_child(&generation.0)
        .unwrap()
        .wait(&|| seeddesk_test_seal::hang_guard::remaining(deadline))
        .unwrap();
    assert!(exited, "generation did not finish its hello");
    let status = loop {
        let mut status: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                generation.0.id(),
                &mut status,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if result == 0 {
            break status;
        }
        let error = std::io::Error::last_os_error();
        assert_eq!(error.raw_os_error(), Some(libc::EINTR), "{error}");
    };
    errors.rewind().unwrap();
    let mut stderr = String::new();
    errors.take(64 * 1024).read_to_string(&mut stderr).unwrap();
    assert!(
        status.si_code == libc::CLD_EXITED && unsafe { status.si_status() } == 0,
        "generation failed: {stderr}"
    );
    output.rewind().unwrap();
    let mut response = String::new();
    output
        .take(64 * 1024)
        .read_to_string(&mut response)
        .unwrap();
    assert_eq!(
        response.lines().count(),
        1 + requests.len(),
        "each handshake request must have one answer"
    );
    let names = std::fs::read_dir(home.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [std::ffi::OsString::from("fixture-os-release")],
        "startup and prebinding messages must create no session files"
    );
    response
}

fn hello(api_version: u32) -> String {
    exchange(api_version, &[])
}

#[test]
fn old_broker_gets_a_decodable_restart_refusal_before_sending_state() {
    // Frozen part of the API-47 response decoder. The rejection envelope is
    // unchanged, so the old broker can report this without decoding a new
    // manifest or a window containing client_connection.
    #[derive(Deserialize)]
    #[serde(tag = "response", rename_all = "snake_case", deny_unknown_fields)]
    enum OldHandshakeResponse {
        Rejected { reason: String },
    }
    // Breaking API additions across versions: 49 lacked keyboard/service/appearance; 50 split them;
    // 51 lacked appearance; 52 lacked retained window focus; 53 lacked peer-held sections; 54
    // lacked seat Caps Lock state.
    const { assert!(DESKTOP_API_VERSION > 47) };
    // Include the immediately preceding broker automatically when the API
    // advances; a stale list must not omit the broker needing this restart.
    for api_version in 47..DESKTOP_API_VERSION {
        let OldHandshakeResponse::Rejected { reason } =
            serde_json::from_str(&hello(api_version)).unwrap();
        assert!(reason.contains("Restart SeedDesk"));
        assert!(reason.contains("already current"));
        assert!(!reason.contains("unknown field"));
    }
}

#[test]
fn matching_broker_still_gets_the_current_manifest() {
    let DesktopResponse::Hello { manifest } =
        serde_json::from_str(&hello(DESKTOP_API_VERSION)).unwrap()
    else {
        panic!("a matching broker was refused");
    };
    assert_eq!(manifest.api_version, DESKTOP_API_VERSION);
    assert_eq!(manifest.state_schema, DESKTOP_STATE_SCHEMA);
    assert!(!manifest.build_id.is_empty());
    // The broker retains this prebinding registry. Its launch recipes must
    // name the private bus that the first bound Restore will prepare, even
    // though exchange() proved Hello has created no session files yet.
    // SAFETY: getuid always succeeds and reads nothing outside the caller.
    let uid = unsafe { libc::getuid() };
    // Pin the content identity of the declared cooperation routes as part of
    // the exact launch recipe; Hello must not publish this file yet.
    let cooperation =
        "cooperation-9f19d90606a76e0c52ed6e4bc7639431d1e98724636b0db0033840e8ff53bf9c.json";
    let holder_arguments = vec![
        format!("--config-file=/run/user/{uid}/seeddesk/accepted-services/bus.conf"),
        format!("--socket-directory=/run/user/{uid}/seeddesk/bus"),
        format!(
            "--sandbox-config-file=/run/user/{uid}/seeddesk/accepted-services/sandbox-bus.conf"
        ),
        "--document-services".to_owned(),
        "--session-services".to_owned(),
        format!("--cooperation-registry=/run/user/{uid}/seeddesk/{cooperation}"),
        "--".to_owned(),
    ];
    assert_eq!(
        manifest
            .repository_application_launcher
            .as_ref()
            .expect("repository applications have a private bus holder")
            .arguments,
        holder_arguments
    );
    let prefix = holder_arguments
        .into_iter()
        .map(|text| ApplicationValue::Literal { text })
        .collect::<Vec<_>>();
    let mut cooperation_prefix = prefix.clone();
    cooperation_prefix.insert(
        cooperation_prefix.len() - 1,
        ApplicationValue::OptionalLaunchParameter {
            name: "cooperation".to_owned(),
            prefix: String::new(),
            suffix: String::new(),
        },
    );
    // An installed program's holder records the exit status the program
    // chose instead of reporting it as a crash of SeedDesk's own build.
    let mut installed_prefix = cooperation_prefix.clone();
    installed_prefix.insert(
        installed_prefix.len() - 1,
        ApplicationValue::Literal {
            text: "--installed-program".to_owned(),
        },
    );
    for (id, expected) in [
        ("file-opener", &prefix),
        ("desktop-entry", &installed_prefix),
        ("desktop-entry-dbus", &prefix),
    ] {
        let application = manifest
            .applications
            .iter()
            .find(|application| application.id == id)
            .expect("the installed-program launcher is declared");
        assert!(
            application.arguments.starts_with(expected),
            "{id}: expected prefix {expected:?}, got {:?}",
            application.arguments
        );
    }
}

#[test]
fn binding_is_required_and_a_wrong_key_permanently_refuses_the_candidate() {
    let key = seeddesk_desktop_contract::current().to_string();
    for requests in [
        vec![serde_json::json!({"request":"export"})],
        vec![
            serde_json::json!({"request":"bind_contract", "key":"0".repeat(64)}),
            serde_json::json!({"request":"bind_contract", "key":key}),
        ],
        vec![
            serde_json::json!({"request":"bind_contract", "key":key}),
            serde_json::json!({"request":"export"}),
        ],
    ] {
        let output = exchange(DESKTOP_API_VERSION, &requests);
        let replies = output
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>();
        for reply in &replies[1..] {
            assert!(matches!(
                reply["response"].as_str(),
                Some("rejected" | "contract_bound")
            ));
        }
        assert_eq!(replies.last().unwrap()["response"], "rejected");
    }
}
