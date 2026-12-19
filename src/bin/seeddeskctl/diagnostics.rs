use crate::preflight::host::JOURNALCTL_PATH;
use anyhow::{bail, Context, Result};
use seeddesk::SERVICE_JOURNAL_IDENTIFIER;
use std::process::Command;

/// Query by SyslogIdentifier, not unit; launched apps run in the session cgroup and log under its
/// unit.
const SERVICE_IDENTIFIER: &str = SERVICE_JOURNAL_IDENTIFIER;

/// Query by `SERVICE_IDENTIFIER` rather than systemd unit because launched apps write from the
/// login session's cgroup.
/// The journal files those entries under the login session's unit instead of SeedDesk's service
/// unit.
pub(crate) fn show_logs() -> Result<()> {
    let probe = Command::new(JOURNALCTL_PATH)
        .args([
            "--identifier",
            SERVICE_IDENTIFIER,
            "--no-pager",
            "--lines=1",
        ])
        .env("LC_ALL", "C")
        .output()
        .context("probe unprivileged SeedDesk journal access")?;
    if !probe.status.success() || journal_access_is_denied(&probe.stderr) {
        bail!(
            "the desktop account cannot read the SeedDesk system journal. Repair: grant it journal read access through the systemd-journal group or a read ACL on the persistent journal, then start a new login session. Verify: {JOURNALCTL_PATH} --identifier {SERVICE_IDENTIFIER} --no-pager --lines=1"
        );
    }
    let status = Command::new(JOURNALCTL_PATH)
        .args([
            "--identifier",
            SERVICE_IDENTIFIER,
            "--follow",
            "--output=short-precise",
        ])
        .env("LC_ALL", "C")
        .status()?;
    if !status.success() {
        bail!(
            "{JOURNALCTL_PATH} could not read the SeedDesk journal and exited with {status}. Repair: grant the desktop account journal read access through the systemd-journal group or a read ACL on the persistent journal, then start a new login session. Verify: {JOURNALCTL_PATH} --identifier {SERVICE_IDENTIFIER} --no-pager --lines=1"
        );
    }
    Ok(())
}

pub(crate) fn journal_access_is_denied(stderr: &[u8]) -> bool {
    let stderr = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    [
        "not seeing messages from other users",
        "insufficient permissions",
        "permission denied",
    ]
    .iter()
    .any(|message| stderr.contains(message))
}
