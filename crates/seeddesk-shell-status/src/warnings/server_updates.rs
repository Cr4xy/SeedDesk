//! Reads SSH server package update notices written by SDScheduler (the desktop never opens SSH;
//! unreachable servers keep their last answer). Clicking a row opens SeedTerm with an unsubmitted
//! sudo/SSH command that drops a rescan marker on exit so SDScheduler re-polls within seconds.

use std::path::Path;

use anyhow::{bail, Result};
use serde::Deserialize;

use seeddesk_core::host_profiles::Backend as UpdateBackend;

use super::{package_row_text, read_notice, Provider, Warning};

pub const SOURCE: &str = "gate-runner-server-updates";
const NOTICE_PATH: &str = ".local/state/seeddesk/server-package-updates.json";
/// The request the upgrade command leaves for one server, by its alias, under
/// the session home (consumed by SDScheduler).
/// It lies beside the notice, so the directory exists whenever a row does.
const RESCAN_PREFIX: &str = ".local/state/seeddesk/server-package-updates.rescan.";
const MAX_NOTICE_BYTES: u64 = 256 * 1024;
/// The longest SSH host alias the gate runner service accepts.
const MAX_ALIAS_BYTES: usize = 255;

#[derive(Deserialize)]
struct Document {
    schema: u32,
    servers: Vec<Server>,
}

#[derive(Deserialize)]
struct Server {
    alias: String,
    backend: UpdateBackend,
    updates: usize,
    /// How many packages they upgrade, of which `packages` names the first.
    package_names: usize,
    packages: Vec<String>,
    /// Follows the exact set of upgrades: a row the person deleted stays away
    /// while that set stands and comes back once a new release joins it.
    identity: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerUpgrade {
    pub alias: String,
    pub backend: UpdateBackend,
}

/// Whether `alias` is one SSH host alias the gate runner service accepts: a
/// letter or digit, then letters, digits and `_ . @ -`. Nothing in it is
/// special to a shell, so it stands in a command unquoted.
fn valid_alias(alias: &str) -> bool {
    let bytes = alias.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_ALIAS_BYTES
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.@-".contains(byte))
}

/// Builds the SeedTerm SSH upgrade command (`None` if alias fails shell-safety validation). Uses
/// `-t` so remote sudo gets a TTY, and `;` instead of `&&` before the rescan marker so
/// partial/failed upgrades still trigger a recount.
pub fn command(alias: &str, backend: UpdateBackend) -> Option<String> {
    valid_alias(alias).then(|| {
        format!(
            "ssh -t {alias} '{}'; touch ~/{RESCAN_PREFIX}{alias}",
            backend.update_command()
        )
    })
}

pub struct ServerUpdates;

impl ServerUpdates {
    fn read(home: &Path) -> Result<Vec<Warning>> {
        read_notice(&home.join(NOTICE_PATH), MAX_NOTICE_BYTES)?
            .map_or_else(|| Ok(Vec::new()), |bytes| rows(&bytes))
    }
}

impl Provider for ServerUpdates {
    fn id(&self) -> &'static str {
        SOURCE
    }

    fn scan(&mut self) -> Result<Option<Vec<Warning>>> {
        let Some(home) = super::session_home() else {
            return Ok(None);
        };
        Self::read(home).map(Some)
    }
}

/// One row for every server of the notice with upgrades waiting, in the
/// notice's order. A server whose alias no listed server can have raises none.
fn rows(bytes: &[u8]) -> Result<Vec<Warning>> {
    let document: Document = serde_json::from_slice(bytes)?;
    if document.schema != 1 {
        bail!("unsupported server package update notice schema");
    }
    Ok(document
        .servers
        .into_iter()
        .filter(|server| server.updates > 0 && valid_alias(&server.alias))
        .filter_map(|server| {
            let names = server
                .packages
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>();
            let (title, detail) = package_row_text(
                server.updates,
                &names,
                server.package_names.max(names.len()),
                &[],
            );
            // An alias may be longer than a key holds; its digest is not.
            let alias = server
                .alias
                .bytes()
                .fold(0xcbf2_9ce4_8422_2325u64, |digest, byte| {
                    (digest ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
                });
            let mut warning = Warning::new(
                SOURCE,
                &format!("upgrades:{alias:016x}:{}", server.identity),
                &format!("{title} on {}", server.alias),
                &detail,
            )?;
            warning.server_upgrade = Some(ServerUpgrade {
                alias: server.alias,
                backend: server.backend,
            });
            Some(warning)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice(servers: serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({"schema": 1, "servers": servers})).unwrap()
    }

    fn server(alias: &str, backend: &str, packages: &[&str], identity: &str) -> serde_json::Value {
        serde_json::json!({
            "alias": alias,
            "backend": backend,
            "updates": packages.len(),
            "package_names": packages.len(),
            "packages": packages,
            "identity": identity,
        })
    }

    #[test]
    fn every_server_with_upgrades_waiting_gets_a_row_of_its_own() {
        let rows = rows(&notice(serde_json::json!([
            server("builder", "dpkg", &["curl", "openssl"], "aa"),
            server("quiet", "dpkg", &[], "bb"),
            server("runner@fedora.example", "dnf", &["kernel"], "cc"),
        ])))
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0].title,
            "2 package updates are ready to install on builder"
        );
        assert_eq!(rows[0].detail, "curl, openssl");
        assert_eq!(
            rows[1].title,
            "1 package update is ready to install on runner@fedora.example"
        );
        let offered = rows
            .iter()
            .map(|row| {
                let upgrade = row.server_package_upgrade().unwrap();
                command(&upgrade.alias, upgrade.backend).unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            offered,
            [
                "ssh -t builder 'sudo apt update && sudo apt upgrade'; \
                 touch ~/.local/state/seeddesk/server-package-updates.rescan.builder",
                "ssh -t runner@fedora.example 'sudo dnf upgrade'; \
                 touch ~/.local/state/seeddesk/server-package-updates.rescan.runner@fedora.example",
            ]
        );
        assert!(rows.iter().all(|row| !row.is_package_upgrade()));
        assert_ne!(rows[0].identity().as_str(), rows[1].identity().as_str());
    }

    #[test]
    fn a_server_row_identity_follows_the_server_and_its_set_of_upgrades() {
        let identity = |alias: &str, set: &str| {
            rows(&notice(serde_json::json!([server(
                alias,
                "pacman",
                &["linux"],
                set
            )])))
            .unwrap()[0]
                .identity()
        };
        let first = identity("builder", "aa");
        assert_eq!(first.as_str(), identity("builder", "aa").as_str());
        assert_ne!(first.as_str(), identity("builder", "ab").as_str());
        assert_ne!(first.as_str(), identity("other", "aa").as_str());
    }

    #[test]
    fn a_server_row_counts_the_packages_the_notice_does_not_name() {
        let mut entry = server("builder", "dpkg", &["curl"], "aa");
        entry["updates"] = 70.into();
        entry["package_names"] = 65.into();
        let rows = rows(&notice(serde_json::json!([entry]))).unwrap();
        assert_eq!(rows[0].detail, "curl and 64 more");
    }

    #[test]
    fn an_alias_a_shell_would_read_raises_no_row_and_no_command() {
        let rows = rows(&notice(serde_json::json!([server(
            "builder; reboot",
            "dpkg",
            &["curl"],
            "aa"
        )])))
        .unwrap();
        assert!(rows.is_empty());
        assert_eq!(command("-oProxyCommand=x", UpdateBackend::Dpkg), None);
        assert_eq!(command("builder'", UpdateBackend::Dpkg), None);
    }

    /// No notice yet is nothing to say; an unreadable one is a failed refresh,
    /// which leaves the last rows standing.
    #[test]
    fn no_notice_reads_as_no_rows_and_a_broken_one_as_a_failure() {
        let home = tempfile::tempdir().unwrap();
        assert!(ServerUpdates::read(home.path()).unwrap().is_empty());
        let path = home.path().join(NOTICE_PATH);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&path, b"{\"schema\": 2, \"servers\": []}").unwrap();
        assert!(ServerUpdates::read(home.path()).is_err());
        seeddesk_atomic_file::write(
            &path,
            notice(serde_json::json!([server(
                "builder",
                "dpkg",
                &["curl"],
                "aa"
            )])),
        )
        .unwrap();
        assert_eq!(ServerUpdates::read(home.path()).unwrap().len(), 1);
    }
}
