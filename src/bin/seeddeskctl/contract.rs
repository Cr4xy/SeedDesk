use seeddesk::desktop_protocol::{DESKTOP_API_VERSION, DESKTOP_STATE_SCHEMA};
use seeddesk::generation_bundle::generation_bundle_contract_version;
use sha2::{Digest, Sha256};
use std::time::Duration;
/// Version 8 supports account launch.
pub(crate) const CONTROLLER_LAUNCH_API_VERSION: u32 = 8;
/// Bump when preflight semantics change without altering hashed values; merge manager waits for
/// restart on token mismatch before staging.
/// Includes `seeddesk::generation_bundle` naming so installed controllers using stale bundle names
/// cannot stage previews.
// Version 9 runs login preflight only as the account and retires the pkexec restart dependency.
const CONTROLLER_PREFLIGHT_POLICY_VERSION: u32 = 9;
pub(crate) const ARTIFACT_PROBE_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const SANDBOX_PROBE_TIMEOUT: Duration = Duration::from_secs(90);
pub(crate) const MAX_BUILD_ID_BYTES: usize = 4096;
pub(crate) const MAX_PROBE_STDERR_BYTES: usize = 64 * 1024;
/// Pinned X server release duplicated from broker and build recipe so pin changes alter the
/// compatibility token.
/// Prevents an installed controller that would deploy a different X server from staging a candidate
/// before restart.
pub(crate) const X_SERVER_VERSION: &str = "24.1.15";
/// SeedDesk Xwayland patches included in the compatibility token alongside the upstream version.
/// Prevents an older controller with unmodified same-version Xwayland from staging a candidate.
const X_SERVER_BUILD: &str = "SeedDesk managed Xwayland cursor shapes 1, client handoff 1";
pub(crate) fn controller_compatibility_version(
    launch_api_version: u32,
    desktop_api_version: u32,
    desktop_state_schema: u32,
    generation_bundle_version: &str,
    preflight_contract_version: &str,
) -> String {
    format!(
        "{launch_api_version}:{desktop_api_version}:{desktop_state_schema}:{generation_bundle_version}:{preflight_contract_version}"
    )
}

pub(crate) fn preflight_contract_version<'a>(
    policy_version: u32,
    components: impl IntoIterator<Item = &'a str>,
) -> String {
    let mut digest = Sha256::new();
    digest.update(b"seeddesk-controller-preflight-contract-v1\0");
    digest.update(policy_version.to_le_bytes());
    for component in components {
        digest.update(
            u64::try_from(component.len())
                .unwrap_or(u64::MAX)
                .to_le_bytes(),
        );
        digest.update(component.as_bytes());
    }
    let digest = digest.finalize();
    seeddesk::digest::hex(digest)
}

fn current_preflight_contract_version() -> String {
    // Hash the discovery policy, not the host's selected path: an installed
    // controller must know every location this generation may use.
    let font_paths = seeddesk::system_fonts::SystemFont::ALL
        .into_iter()
        .flat_map(seeddesk::system_fonts::SystemFont::candidates)
        .map(|path| path.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("\0");
    preflight_contract_version(
        CONTROLLER_PREFLIGHT_POLICY_VERSION,
        [
            &font_paths,
            X_SERVER_VERSION,
            X_SERVER_BUILD,
            crate::device_groups::PREFLIGHT_POLICY,
        ],
    )
}

pub(crate) fn current_controller_compatibility_version() -> String {
    let preflight_contract_version = current_preflight_contract_version();
    let base = controller_compatibility_version(
        CONTROLLER_LAUNCH_API_VERSION,
        DESKTOP_API_VERSION,
        DESKTOP_STATE_SCHEMA,
        &generation_bundle_contract_version(),
        &preflight_contract_version,
    );
    format!("{base}:{}", seeddesk_desktop_contract::current())
}
