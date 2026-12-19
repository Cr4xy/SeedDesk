//! Reads Mutator's `rust-toolchain.toml` scan notice; clicking a row prepares a Mutator chat to
//! install that exact release and move the pin. Missing toolchain stores or unrun scans show
//! nothing, and stale notices fall back to `super::update_checks`.

use std::path::Path;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Deserializer};

use super::{
    update_checks::{self, Check, Checked, Circumstances},
    Provider, Warning,
};

pub const SOURCE: &str = "rust-toolchain";
const NOTICE_PATH: &str = ".local/state/seeddesk/rust-toolchain-upgrade.json";
const MAX_NOTICE_BYTES: u64 = 64 * 1024;

#[derive(Deserialize)]
struct Document {
    schema: u32,
    #[serde(deserialize_with = "Option::deserialize")]
    notice: Option<Notice>,
    /// Epoch seconds when Rust's release server last answered: `Some(None)` for `null` (never
    /// answered), `None` when omitted by older notices.
    #[serde(default, deserialize_with = "stated")]
    checked_unix: Option<Option<f64>>,
}

/// A field that is present, as `Some`, even when it is `null`.
fn stated<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Option<f64>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
struct Notice {
    /// The release the row offers: a new release is a new offer, so a person
    /// who deleted the row for one release is shown the next one again.
    key: String,
    title: String,
    detail: String,
}

/// Whether `text` names one exact release, `1.97.1`, the only form the pin
/// and the Mutator's preparation accept.
fn is_exact_release(text: &str) -> bool {
    let parts = text.split('.').collect::<Vec<_>>();
    parts.len() == 3
        && parts.iter().all(|part| {
            !part.is_empty() && part.len() <= 9 && part.bytes().all(|byte| byte.is_ascii_digit())
        })
}

fn rows(bytes: &[u8]) -> Result<(Vec<Warning>, Checked)> {
    let document: Document = serde_json::from_slice(bytes)?;
    if document.schema != 1 {
        bail!("unsupported Rust upgrade notice schema");
    }
    let checked = Checked::stated(document.checked_unix);
    let Some(notice) = document.notice else {
        return Ok((Vec::new(), checked));
    };
    if !is_exact_release(&notice.key) {
        bail!("the Rust upgrade notice names no exact release");
    }
    let rows = Warning::new(SOURCE, &notice.key, &notice.title, &notice.detail)
        .into_iter()
        .collect();
    Ok((rows, checked))
}

pub struct RustToolchain;

impl RustToolchain {
    /// Nothing without Maintainer Mode: the Rust pin is SeedDesk's own, and
    /// only its maintainer moves it.
    pub fn read(home: &Path, at: &Circumstances) -> Result<Vec<Warning>> {
        if !at.maintainer_mode {
            return Ok(Vec::new());
        }
        update_checks::current_rows(
            Check::RustReleases,
            &home.join(NOTICE_PATH),
            MAX_NOTICE_BYTES,
            at,
            rows,
        )
        .context("read the Rust upgrade notice")
    }
}

impl Provider for RustToolchain {
    fn id(&self) -> &'static str {
        SOURCE
    }

    fn scan(&mut self) -> Result<Option<Vec<Warning>>> {
        let Some(home) = super::session_home() else {
            return Ok(None);
        };
        Self::read(home, &Circumstances::of(home)).map(Some)
    }
}

/// The row this source raises when `release` is out and SeedDesk pins
/// `pinned`, worded as the scan words it, for the shell's tests.
#[cfg(any(test, feature = "test-support"))]
pub fn for_test(release: &str, pinned: &str) -> Warning {
    Warning::new(
        SOURCE,
        release,
        &format!("Rust {release} is out; SeedDesk builds with {pinned}"),
        "Press to prepare a Mutator chat that moves SeedDesk to it.",
    )
    .expect("a test names a release")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice(key: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "schema": 1, "root": "/repo", "notice": {
                "key": key, "release": key, "pinned": "1.97.1",
                "title": format!("Rust {key} is out; SeedDesk builds with 1.97.1"),
                "detail": "Press to prepare a Mutator chat that moves SeedDesk to it.",
                "opening": "Move SeedDesk to Rust.",
            }
        }))
        .unwrap()
    }

    #[test]
    fn a_notice_raises_one_row_for_its_release() {
        let [row] = rows(&notice("1.99.0")).unwrap().0.try_into().unwrap();
        assert_eq!(row.rust_toolchain_upgrade(), Some("1.99.0"));
        assert_eq!(row.title, "Rust 1.99.0 is out; SeedDesk builds with 1.97.1");
        assert!(!row.is_package_upgrade() && row.dependency_update_key().is_none());
        assert_eq!(row, for_test("1.99.0", "1.97.1"));
    }

    #[test]
    fn a_pin_that_caught_up_takes_the_row_away() {
        assert!(rows(br#"{"schema":1,"root":"/repo","notice":null}"#)
            .unwrap()
            .0
            .is_empty());
    }

    #[test]
    fn a_notice_this_version_cannot_use_is_a_failed_reading() {
        for unusable in [
            br#"{"schema":2,"notice":null}"#.to_vec(),
            br#"{"schema":1}"#.to_vec(),
            b"partial".to_vec(),
            notice("stable"),
            notice("1.99"),
        ] {
            assert!(rows(&unusable).is_err());
        }
    }

    #[test]
    fn a_new_release_is_a_new_concern_and_the_same_one_is_not() {
        assert_ne!(
            for_test("1.99.0", "1.97.1").identity(),
            for_test("1.100.0", "1.97.1").identity()
        );
        assert_eq!(
            for_test("1.99.0", "1.97.1").identity(),
            for_test("1.99.0", "1.98.0").identity()
        );
    }

    #[test]
    fn a_notice_says_when_the_release_server_last_answered() {
        let mut document: serde_json::Value = serde_json::from_slice(&notice("1.99.0")).unwrap();
        assert_eq!(
            rows(&serde_json::to_vec(&document).unwrap()).unwrap().1,
            Checked::Unstated
        );
        document["checked_unix"] = serde_json::json!(1_791_263_449);
        assert_eq!(
            rows(&serde_json::to_vec(&document).unwrap()).unwrap().1,
            Checked::At(1_791_263_449)
        );
        document["checked_unix"] = serde_json::Value::Null;
        assert_eq!(
            rows(&serde_json::to_vec(&document).unwrap()).unwrap().1,
            Checked::Never
        );
    }

    /// The Rust pin is SeedDesk's own: without Maintainer Mode its notice
    /// raises nothing, not even that it went out of date.
    #[test]
    fn without_maintainer_mode_a_rust_notice_raises_nothing() {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join(".local/state/seeddesk");
        std::fs::create_dir_all(&directory).unwrap();
        let now = 1_791_263_449;
        let mut document: serde_json::Value = serde_json::from_slice(&notice("1.99.0")).unwrap();
        document["checked_unix"] = serde_json::json!(now);
        seeddesk_atomic_file::write(
            directory.join("rust-toolchain-upgrade.json"),
            serde_json::to_vec(&document).unwrap(),
        )
        .unwrap();
        let mut at = Circumstances {
            now,
            choices: Some(seeddesk_ui::network_activity::Preferences::ENABLED),
            facts: Default::default(),
            maintainer_mode: true,
        };
        assert!(!RustToolchain::read(home.path(), &at).unwrap().is_empty());
        at.maintainer_mode = false;
        assert!(RustToolchain::read(home.path(), &at).unwrap().is_empty());
    }

    #[test]
    fn no_notice_yet_says_nothing() {
        let home = tempfile::tempdir().unwrap();
        let now = 1_791_263_449;
        let at = Circumstances {
            now,
            choices: Some(Default::default()),
            facts: Default::default(),
            maintainer_mode: true,
        };
        assert!(RustToolchain::read(home.path(), &at).unwrap().is_empty());
        let directory = home.path().join(".local/state/seeddesk");
        std::fs::create_dir_all(&directory).unwrap();
        let mut document: serde_json::Value = serde_json::from_slice(&notice("1.99.0")).unwrap();
        document["checked_unix"] = serde_json::json!(now);
        seeddesk_atomic_file::write(
            directory.join("rust-toolchain-upgrade.json"),
            serde_json::to_vec(&document).unwrap(),
        )
        .unwrap();
        assert_eq!(RustToolchain::read(home.path(), &at).unwrap().len(), 1);
    }
}
