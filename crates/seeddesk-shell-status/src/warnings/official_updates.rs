//! Official upstream commits missing from the local canonical branch. The
//! background Mutator check owns Git; this provider only reads its report.

use anyhow::{bail, Result};
use seeddesk_ui::network_activity::{
    is_official_commit, OfficialUpdateDocument, MAX_OFFICIAL_NOTICE_BYTES, OFFICIAL_NOTICE_PATH,
    OFFICIAL_UPSTREAM,
};

use super::{
    update_checks::{self, Check, Checked, Circumstances},
    Provider, Warning,
};

pub const SOURCE: &str = "seeddesk-official-updates";

/// Command typed into SeedTerm for fast-forward (never auto-submitted; user must press Enter).
/// Rejects non-absolute paths or paths containing single quotes or control chars so single-quoting
/// stays plain text.
pub fn update_command(checkout: &std::path::Path) -> Option<String> {
    let path = checkout.to_str()?;
    (checkout.is_absolute() && !path.chars().any(|c| c == '\'' || c.is_control()))
        .then(|| format!("cd '{path}' && make update"))
}

fn rows(bytes: &[u8]) -> Result<(Vec<Warning>, Checked)> {
    let document: OfficialUpdateDocument = serde_json::from_slice(bytes)?;
    if document.schema != 1 || document.upstream != OFFICIAL_UPSTREAM {
        bail!("unsupported official update report");
    }
    let checked = document.checked_unix.map_or(Checked::Never, Checked::At);
    if let Some(notice) = document.notice {
        if !is_official_commit(&notice.key) || document.upstream_oid.as_deref() != Some(&notice.key)
        {
            bail!("the official update report names no exact commit");
        }
        let mut warning = Warning::new(
            SOURCE,
            &format!("official:{}", notice.key),
            &notice.title,
            &notice.detail,
        );
        if let Some(warning) = warning.as_mut() {
            if notice.fast_forward {
                warning.official_press = super::OfficialPress::Terminal(document.root);
            } else if notice.refusal.is_some() {
                warning.official_press = super::OfficialPress::Refused;
            }
        }
        return Ok((warning.into_iter().collect(), checked));
    }
    let error = if document.comparison_error.is_some() {
        document.comparison_error
    } else if document.checked_unix.is_none() {
        document.error
    } else {
        None
    };
    let mut rows = Vec::new();
    if let Some(error) = error {
        if let Some(mut warning) = Warning::new(
            SOURCE,
            "unavailable",
            "Official SeedDesk updates could not be checked",
            &error,
        ) {
            warning.application =
                Some(seeddesk_core::shell_protocol::SETTINGS_APPLICATION_ID.to_owned());
            warning.section = Some("network-activity".to_owned());
            rows.push(warning);
        }
    }
    Ok((rows, checked))
}

pub struct OfficialUpdates;

impl Provider for OfficialUpdates {
    fn id(&self) -> &'static str {
        SOURCE
    }

    fn scan(&mut self) -> Result<Option<Vec<Warning>>> {
        let Some(home) = super::session_home() else {
            return Ok(None);
        };
        update_checks::current_rows(
            Check::OfficialUpdates,
            &home.join(OFFICIAL_NOTICE_PATH),
            MAX_OFFICIAL_NOTICE_BYTES,
            &Circumstances::of(home),
            rows,
        )
        .map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn official_offers_have_their_own_identity_and_only_an_exact_commit_is_actionable() {
        let commit = "a".repeat(40);
        let mut document = json!({"schema":1, "root":"/repo", "upstream":OFFICIAL_UPSTREAM,
            "checked_unix":1000, "upstream_oid":commit, "notice":{"key":commit,
                "title":"Official SeedDesk updates available — 2 commits", "detail":"Review and integrate.", "opening":"Merge the official update."}});
        let (warnings, checked) = rows(&serde_json::to_vec(&document).unwrap()).unwrap();
        assert_eq!(checked, Checked::At(1000));
        assert_eq!(
            warnings[0].official_update_key(),
            Some(format!("official:{commit}").as_str())
        );
        assert!(warnings[0].dependency_update_key().is_none());
        assert!(warnings[0].official_fast_forward().is_none());
        // A checkout without commits of its own is offered `make update` in a
        // terminal for its own checkout, and no Mutator chat.
        document["notice"]["fast_forward"] = json!(true);
        let (warnings, _) = rows(&serde_json::to_vec(&document).unwrap()).unwrap();
        assert!(warnings[0].official_update_key().is_none());
        assert_eq!(
            warnings[0].official_fast_forward(),
            Some(std::path::Path::new("/repo"))
        );
        assert_eq!(
            update_command(std::path::Path::new("/home/me/Seed Desk")).as_deref(),
            Some("cd '/home/me/Seed Desk' && make update")
        );
        assert_eq!(update_command(std::path::Path::new("/a'; reboot; '")), None);
        assert_eq!(update_command(std::path::Path::new("relative")), None);
        document["notice"]["fast_forward"] = json!(false);
        // A computer that cannot run the checks a merge needs is told why on
        // the row, which then prepares nothing.
        document["notice"]["refusal"] = json!("/dev/kvm cannot be opened");
        document["notice"]["detail"] = json!("This computer cannot run the checks.");
        let (warnings, _) = rows(&serde_json::to_vec(&document).unwrap()).unwrap();
        assert!(warnings[0].official_update_key().is_none());
        assert!(warnings[0].official_fast_forward().is_none());
        assert_eq!(warnings[0].detail, "This computer cannot run the checks.");
        document["notice"]["refusal"] = serde_json::Value::Null;
        document["notice"]["key"] = json!("main");
        assert!(rows(&serde_json::to_vec(&document).unwrap()).is_err());
        document["notice"] = serde_json::Value::Null;
        assert!(rows(&serde_json::to_vec(&document).unwrap())
            .unwrap()
            .0
            .is_empty());
        document["comparison_error"] = json!("The histories have no common ancestor.");
        let warning = rows(&serde_json::to_vec(&document).unwrap())
            .unwrap()
            .0
            .remove(0);
        assert!(warning.official_update_key().is_none());
        assert_eq!(warning.section.as_deref(), Some("network-activity"));
    }
}
