use anyhow::{bail, Context, Result};
use seeddesk::desktop_observation::DesktopObservation;
use seeddesk::widget_inspection::UiInventory;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::FileTypeExt;
use std::path::PathBuf;
use std::time::Duration;
pub(crate) const GENERATION_CONTROL_PATH: &str = seeddesk::locations::GENERATION_CONTROL_PATH;
/// Must match the broker generation-worker's protocol version.
pub(crate) const GENERATION_CONTROL_VERSION: u32 = 7;
pub(crate) const MAX_GENERATION_CONTROL_MESSAGE_BYTES: usize = 256 * 1024;
const GENERATION_CONTROL_IO_TIMEOUT: Duration = Duration::from_secs(30);

/// The caller-chosen identity a generation-control answer echoes back. The
/// broker reads no meaning out of it and only pins its shape, so both sides
/// agree on that shape before anything is sent.
pub(crate) fn validate_opaque_request_id(description: &str, value: &str) -> Result<()> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        bail!("{description} is not a canonical lowercase SHA-256 digest");
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
pub(crate) struct GenerationControlRequest {
    pub(crate) version: u32,
    // The flattened command owns strict unknown-field validation. Applying
    // `deny_unknown_fields` to this wrapper makes Serde reject `command`
    // itself before the flattened enum can consume it.
    #[serde(flatten)]
    pub(crate) command: GenerationControlCommand,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ExpectedUserApplication {
    // A struct variant enforces deny_unknown_fields for this identity too.
    Absent {},
    Installed {
        build_id: String,
        build_inputs: Option<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExpectedActiveGeneration {
    pub(crate) candidate_id: String,
    pub(crate) build_id: String,
    pub(crate) activation_token: String,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum GenerationControlCommand {
    ActivateBundle {
        candidate_id: String,
    },
    ActivateApplications {
        preview_id: String,
        build_id: String,
        catalog: PathBuf,
        applications: BTreeMap<String, PathBuf>,
        removed: BTreeSet<String>,
    },
    /// An app preview of applications from several builds: `catalogs` names
    /// each build's catalog, and each executable must answer the build of the
    /// one catalog that lists it; `build_id` is the preview's own.
    ActivateApplicationBuilds {
        preview_id: String,
        build_id: String,
        catalogs: BTreeMap<String, PathBuf>,
        applications: BTreeMap<String, PathBuf>,
        removed: BTreeSet<String>,
    },
    ActivateScopedApplications {
        preview_id: String,
        build_id: String,
        catalogs: BTreeMap<String, PathBuf>,
        applications: BTreeMap<String, PathBuf>,
        removed: BTreeSet<String>,
        expected_user_applications: BTreeMap<String, ExpectedUserApplication>,
        expected_active_generation: Option<ExpectedActiveGeneration>,
    },
    ReplaceBundledApplications {
        request_id: String,
        build_id: String,
        applications: BTreeMap<String, PathBuf>,
    },
    /// Counterpart to `confirm_active` for non-generation replacements, binding `activation_token`
    /// to the full replacement identity.
    /// Prevents confirming a token when the caller expects a different build or application set.
    ConfirmBundledApplications {
        request_id: String,
        build_id: String,
        applications: Vec<String>,
        activation_token: String,
    },
    /// Installs, replaces, and removes persistent user-application entries in one change.
    /// `catalog` must hold exactly the entries in `applications`, and is `None` for removal-only
    /// changes.
    UpdateUserApplications {
        catalog: Option<PathBuf>,
        applications: BTreeMap<String, PathBuf>,
        #[serde(default)]
        build_inputs: BTreeMap<String, String>,
        removed: BTreeSet<String>,
    },
    UserApplications {},
    ConfirmActive {
        candidate_id: String,
        activation_token: String,
    },
    ObserveDesktop {},
    UiInventory {},
    CapturePerformance {
        interval_seconds: u64,
        window_seconds: u64,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum GenerationControlResponse {
    Activated {
        version: u32,
        candidate_id: String,
        build_id: String,
        activation_token: String,
    },
    Confirmed {
        version: u32,
        candidate_id: String,
        build_id: String,
        activation_token: String,
    },
    ApplicationsReplaced {
        version: u32,
        request_id: String,
        build_id: String,
        applications: Vec<String>,
        activation_token: String,
    },
    BundledApplicationsConfirmed {
        version: u32,
        request_id: String,
        build_id: String,
        applications: Vec<String>,
        activation_token: String,
    },
    Observed {
        version: u32,
        observation: DesktopObservation,
    },
    Inventory {
        version: u32,
        inventory: UiInventory,
    },
    UserApplications {
        version: u32,
        applications: Vec<UserApplicationSummary>,
    },
    PerformanceCapturing {
        version: u32,
        interval_seconds: u64,
        window_seconds: u64,
    },
    Rejected {
        version: u32,
        reason: String,
    },
}
/// One entry of the persistent user application layer, as the broker reports
/// it: its ID, the build its executable answers, and whether launches of the
/// ID start it now.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UserApplicationSummary {
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) repository: Option<String>,
    pub(crate) build_id: String,
    pub(crate) build_inputs: Option<String>,
    pub(crate) laid_over: bool,
    #[serde(default)]
    pub(crate) preview_suppressed: bool,
}

pub(crate) fn send_generation_control(
    request: &GenerationControlRequest,
) -> Result<GenerationControlResponse> {
    serde_json::from_slice(&send_control_bytes(&serde_json::to_vec(request)?)?)
        .context("decode generation control response")
}

fn send_control_bytes(encoded: &[u8]) -> Result<Vec<u8>> {
    let layout = if std::env::var_os("SEEDDESK_RUNTIME_LAYOUT").is_some() {
        seeddesk::locations::RuntimeLocations::from_session()?
    } else {
        // Ordinary host-terminal controller commands have no session parent.
        seeddesk::locations::RuntimeLocations::from_host()?
    };
    send_control_bytes_for(&layout, encoded)
}

fn send_control_bytes_for(
    layout: &seeddesk::locations::RuntimeLocations,
    encoded: &[u8],
) -> Result<Vec<u8>> {
    let socket_path = layout.resolve(GENERATION_CONTROL_PATH);
    let socket = socket_path.as_path();
    let metadata = fs::symlink_metadata(socket).with_context(|| {
        format!(
            "SeedDesk generation control socket {} is unavailable",
            socket.display()
        )
    })?;
    if metadata.file_type().is_symlink() || !metadata.file_type().is_socket() {
        bail!(
            "SeedDesk generation control endpoint {} is not a real Unix socket",
            socket.display()
        );
    }
    if encoded.len() > MAX_GENERATION_CONTROL_MESSAGE_BYTES {
        bail!("generation control request exceeds the protocol limit");
    }
    let mut stream = seeddesk::unix_socket::connect_broker(layout, "generation-control.sock", None)
        .with_context(|| {
            format!(
                "connect to SeedDesk generation control socket {}",
                socket.display()
            )
        })?;
    // No read timeout: broker owns transaction timeouts; timing out here risks reporting failure on
    // a committing generation.
    stream.set_write_timeout(Some(GENERATION_CONTROL_IO_TIMEOUT))?;
    stream
        .write_all(encoded)
        .context("write generation control request")?;
    stream
        .shutdown(Shutdown::Write)
        .context("finish generation control request")?;
    let mut response_bytes = Vec::new();
    stream
        .take((MAX_GENERATION_CONTROL_MESSAGE_BYTES + 1) as u64)
        .read_to_end(&mut response_bytes)
        .context("read generation control response")?;
    if response_bytes.len() > MAX_GENERATION_CONTROL_MESSAGE_BYTES {
        bail!("generation control response exceeds the protocol limit");
    }
    Ok(response_bytes)
}

/// Fixed read-only requests for external diagnostic clients. Callers select
/// neither a socket path nor an arbitrary broker operation.
pub(crate) fn broker_build_identity(
    layout: &seeddesk::locations::RuntimeLocations,
) -> Result<String> {
    let (_, build) = query_broker_identity(|request| send_control_bytes_for(layout, request))?;
    Ok(build)
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
enum BrokerIdentityResponse {
    Identity { version: u32, build_id: String },
    Rejected { version: u32, reason: String },
}

/// Only this read-only identity query follows a broker-reported version over the authenticated
/// endpoint; mutating commands never negotiate versions.
/// Ends on a second refusal or changed answer version.
pub(crate) fn query_broker_identity(
    mut send: impl FnMut(&[u8]) -> Result<Vec<u8>>,
) -> Result<(u32, String)> {
    let mut query = |version| -> Result<BrokerIdentityResponse> {
        let request = serde_json::to_vec(
            &serde_json::json!({"version":version, "command":"broker_identity"}),
        )?;
        serde_json::from_slice(&send(&request)?).context("decode broker identity response")
    };
    let mut version = GENERATION_CONTROL_VERSION;
    let response = match query(version)? {
        BrokerIdentityResponse::Rejected {
            version: reported, ..
        } if reported != 0 && reported != version => {
            version = reported;
            query(version)?
        }
        response => response,
    };
    match response {
        BrokerIdentityResponse::Identity {
            version: answered,
            build_id,
        } => {
            anyhow::ensure!(
                answered == version,
                "The running desktop changed its answer while SeedDesk was reading its build. Try again."
            );
            seeddesk::desktop_protocol::validate_build_identity(&build_id)?;
            Ok((version, build_id))
        }
        BrokerIdentityResponse::Rejected { reason, .. } => {
            bail!("The running desktop could not report which build it uses: {reason}")
        }
    }
}

pub(crate) fn desktop_contract() -> Result<()> {
    print_read_query(
        serde_json::json!({"version":GENERATION_CONTROL_VERSION, "command":"desktop_contract"}),
        "desktop_contract",
    )
}

pub(crate) fn broker_identity() -> Result<()> {
    let (version, build_id) = query_broker_identity(send_control_bytes)?;
    println!(
        "{}",
        serde_json::json!({"version":version, "status":"identity", "build_id":build_id})
    );
    Ok(())
}
pub(crate) fn inspect_window_session(session: &str) -> Result<()> {
    anyhow::ensure!(
        seeddesk::window_access::valid_session(session),
        "window session identity is malformed"
    );
    print_read_query(
        serde_json::json!({"version":GENERATION_CONTROL_VERSION,
        "command":"window_session", "session":session, "request":{"action":"inspect"}}),
        "window_session",
    )
}
fn print_read_query(request: serde_json::Value, status: &str) -> Result<()> {
    let response: serde_json::Value =
        serde_json::from_slice(&send_control_bytes(&serde_json::to_vec(&request)?)?)?;
    anyhow::ensure!(
        response["version"] == GENERATION_CONTROL_VERSION && response["status"] == status,
        "the broker refused or could not answer this diagnostic query: {response}"
    );
    println!("{}", serde_json::to_string(&response)?);
    Ok(())
}

#[cfg(test)]
mod endpoint_tests {
    use super::*;
    use std::os::unix::{fs::PermissionsExt, net::UnixListener};

    #[test]
    fn controller_requests_reach_the_selected_broker() {
        seeddesk_test_seal::seal_test!();
        let home = tempfile::tempdir().unwrap();
        fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let account = seeddesk::locations::RuntimeLocations::test_account(
            unsafe { libc::geteuid() },
            home.path(),
        );
        seeddesk::runtime_installation::prepare_session_socket_directory(&account).unwrap();
        let layout = account;
        fs::create_dir_all(layout.runtime_directory()).unwrap();
        let listener = UnixListener::bind(layout.resolve(GENERATION_CONTROL_PATH)).unwrap();
        let request = serde_json::to_vec(
            &serde_json::json!({"version":GENERATION_CONTROL_VERSION,"command":"broker_identity"}),
        )
        .unwrap();
        std::thread::scope(|scope| {
            let expected = &request;
            let server = scope.spawn(move || {
                let mut peer = listener.accept().unwrap().0;
                peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
                let mut received = Vec::new();
                peer.read_to_end(&mut received).unwrap();
                assert_eq!(received, *expected);
                peer.write_all(br#"{"version":4,"status":"identity"}"#)
                    .unwrap();
                peer.shutdown(Shutdown::Both).unwrap();
            });
            assert_eq!(
                send_control_bytes_for(&layout, &request).unwrap(),
                br#"{"version":4,"status":"identity"}"#
            );
            server.join().unwrap();
        });
    }

    #[test]
    fn window_inspection_refuses_a_noncanonical_identity_before_connecting() {
        for value in ["", "another/session", "0123456789ABCDEF0123456789ABCDEF"] {
            assert!(inspect_window_session(value)
                .unwrap_err()
                .to_string()
                .contains("identity is malformed"));
        }
    }
}
