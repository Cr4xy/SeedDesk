//! Durable capability approvals for external Asset Repositories:
//! `~/.config/seeddesk/app-repository-approvals.json`.
//!
//! ```json
//! {
//!   "schema": 1,
//!   "repositories": {
//!     "tools": {
//!       "commit": "<commit>",
//!       "highest_risk": "isolated_offline",
//!       "apps": {
//!         "clock": {
//!           "background": false
//!         }
//!       },
//!       "themes": ["paper"],
//!       "approved_unix_ms": 1790000000000
//!     }
//!   }
//! }
//! ```
//!
//! Whenever the person approves an external repository commit in Settings,
//! SeedDesk snapshots the repository's statically inspected apps, capabilities,
//! and themes here before updating `app-repositories.json`. Later guardian,
//! builder, and theme-installer checks compare the immutable Git tree of any
//! approved commit against this snapshot and fail closed whenever new packages
//! or expanded capabilities appear or this file cannot be read.
//!
//! The format and how it is read are `seeddesk-asset-approvals`', re-exported
//! here, so the broker reads exactly what this module writes. All writes are
//! guarded by [`LockPurpose::ConfigurationWrite`] on
//! [`lock::configuration_lock`], written owner-only (`0600`) via
//! [`private_files`], and synced durably before taking their name. A file this
//! version cannot read or written by a newer SeedDesk is never overwritten.
//!
//! The themes' approved modules are kept beside the record, in
//! `app-repository-theme-modules.json`
//! ([`seeddesk_asset_approvals::theme_modules`]), under the same lock and
//! written ahead of the record they belong to. Missing or unreadable, that
//! file approves no module and changes nothing else; only approving a module
//! needs it to be writable.
//!
//! Older releases recorded screen access in `app-repository-theme-sight.json`.
//! Keep that record readable for compatibility. The broker uses only the
//! separate decisions in [`theme_permissions`] for runtime access. A reviewed
//! module digest establishes its provenance. Execution also requires the
//! theme to request and receive the `run_module` permission.

use crate::{
    capabilities::RepositoryRiskProfile,
    locations::Locations,
    lock::{self, LockPurpose, Wait},
    name::RepositoryName,
    private_files,
};
pub use seeddesk_asset_approvals::approvals::{
    approved_theme_module, approved_theme_sight, installed_build_may_run, parse, read_file, render,
    Approvals, ApprovalsError, ApprovedRepository, APPROVALS_SCHEMA, MAX_APPROVALS_BYTES,
};
use seeddesk_asset_approvals::theme_modules::{self, ThemeModules};
pub use seeddesk_asset_approvals::theme_permissions::{
    self, ThemeDecision, ThemeGrants, ThemeRequest, ThemeSource,
};
use seeddesk_asset_approvals::theme_sight::{self, ThemeSight};
use std::{collections::BTreeSet, io, path::Path};

impl RepositoryRiskProfile {
    /// Snapshot reviewed apps, themes, and module digests; grants no theme permissions.
    /// Pass an empty legacy `sighted` set for new revisions, or use `Self::without_theme_modules`
    /// when changing trust without review.
    pub fn approval(
        &self,
        commit: &str,
        sighted: &BTreeSet<String>,
        approved_unix_ms: u64,
    ) -> Result<ApprovedRepository, String> {
        if let Some(theme) = sighted
            .iter()
            .find(|theme| !self.theme_effects.contains(*theme))
        {
            return Err(format!(
                "“{theme}” draws nothing that could see the screen, so it cannot be let see it"
            ));
        }
        let mut record = ApprovedRepository::new(
            commit,
            self.highest_risk,
            self.approved_apps(),
            self.approved_themes(),
            approved_unix_ms,
        )?
        .with_theme_modules(self.theme_modules.clone())?;
        record.theme_sight = sighted.clone();
        record.validate()?;
        Ok(record)
    }

    /// The same profile naming no theme's module, for an approval recorded
    /// without showing the person what the commit brings: it lets no module
    /// run until they approve the commit again.
    #[must_use]
    pub fn without_theme_modules(&self) -> Self {
        Self {
            theme_modules: std::collections::BTreeMap::new(),
            ..self.clone()
        }
    }
}

/// Read the capability approvals file for `locations`, and with it the theme
/// modules approved and the themes granted sight of the screen, none while
/// their own files cannot be read.
pub fn read(locations: &Locations) -> Result<Approvals, ApprovalsError> {
    let modules = read_theme_modules(locations).unwrap_or_default();
    let sight = read_theme_sight(locations).unwrap_or_default();
    Ok(read_file(&locations.approvals())?
        .with_theme_modules(&modules)
        .with_theme_sight(&sight))
}

/// Use the snapshot the person actually reviewed. Re-read it under the
/// configuration lock so a second open window cannot undo a withdrawal.
/// The caller supplies the request from the verified theme manifest.
pub fn set_theme_permissions(
    locations: &Locations,
    expected: &ThemeGrants,
    decision: ThemeDecision,
) -> Result<ThemeGrants, ApprovalsError> {
    let _held = lock::acquire(
        &lock::configuration_lock(locations),
        LockPurpose::ConfigurationWrite,
        Wait::Yes,
    )
    .map_err(ApprovalsError::Io)?;
    let mut grants = theme_permissions::read_under_home(locations.home())?;
    if &grants != expected {
        return Err(ApprovalsError::Invalid(
            "Theme permissions changed. Review the current choices again.".into(),
        ));
    }
    // A withdrawal must remain possible even when the source has gone.
    let withdrawing = grants
        .decision(&decision.request)
        .is_some_and(|old| decision.granted.0.is_subset(&old.0));
    if !withdrawing {
        check_theme_source(locations, &decision)?;
    }
    grants.replace(decision)?;
    if &grants != expected {
        write_locked(
            locations,
            &locations.theme_permissions(),
            &grants.to_bytes()?,
        )
        .map_err(ApprovalsError::Io)?;
    }
    Ok(grants)
}

/// Also check the current listing for installations. The broker checks
/// the exact loaded version and manifest again before using any grant.
fn check_theme_source(
    locations: &Locations,
    decision: &ThemeDecision,
) -> Result<(), ApprovalsError> {
    use crate::capabilities::ThemePermission;
    let changed = || {
        ApprovalsError::Invalid("The theme's repository approval changed. Review it again.".into())
    };
    let configuration = || crate::configuration::read(locations).map_err(|_| changed());
    match &decision.request.source {
        ThemeSource::BuiltIn { .. } => return Err(changed()),
        ThemeSource::Preview { .. } => {}
        ThemeSource::CoDev { repository, .. } => {
            if !configuration()?
                .repository(repository)
                .is_some_and(|entry| entry.trust.is_co_dev())
            {
                return Err(changed());
            }
        }
        ThemeSource::External {
            repository,
            commit,
            approved_unix_ms,
            ..
        } => {
            let listed = configuration()?;
            let entry = listed
                .repository(repository)
                .filter(|entry| entry.trust.is_external())
                .ok_or_else(changed)?;
            let approvals = read(locations)?;
            let record = approvals.repository(repository).ok_or_else(changed)?;
            let id = &decision.request.id;
            if entry.approved_commit.as_ref() != Some(commit)
                || &record.commit != commit
                || &record.approved_unix_ms != approved_unix_ms
                || !record.themes.contains(id)
                || (decision.granted.0.contains(&ThemePermission::RunModule)
                    && !record.theme_modules.contains_key(id))
            {
                return Err(changed());
            }
        }
    }
    Ok(())
}

fn forget_theme_permissions_locked(
    locations: &Locations,
    name: &RepositoryName,
) -> Result<(), ApprovalsError> {
    // A damaged file grants nothing. Leave it intact and let the person
    // remove the repository or withdraw its approval anyway.
    if let Ok(mut grants) = theme_permissions::read_under_home(locations.home()) {
        if grants.forget_repository(name)? {
            write_locked(
                locations,
                &locations.theme_permissions(),
                &grants.to_bytes()?,
            )
            .map_err(ApprovalsError::Io)?;
        }
    }
    Ok(())
}

pub fn read_theme_sight(locations: &Locations) -> Result<ThemeSight, ApprovalsError> {
    theme_sight::read_file(&locations.theme_sight())
        .map_err(|error| ApprovalsError::ThemeSight(Box::new(error)))
}

/// Update the legacy sight record for an approved theme under the
/// configuration lock. Does not change any runtime permission. Current
/// callers use [`set_theme_permissions`] for individual decisions.
pub fn set_theme_sight(
    locations: &Locations,
    name: &RepositoryName,
    theme: &str,
    granted: bool,
) -> Result<(), ApprovalsError> {
    let _held = lock::acquire(
        &lock::configuration_lock(locations),
        LockPurpose::ConfigurationWrite,
        Wait::Yes,
    )
    .map_err(ApprovalsError::Io)?;
    let mut approvals = read(locations)?;
    let record = approvals
        .repositories
        .get_mut(name)
        .filter(|record| record.themes.contains(theme))
        .ok_or_else(|| {
            ApprovalsError::Invalid(format!("“{theme}” is no theme approved for “{name}”"))
        })?;
    if granted {
        record.theme_sight.insert(theme.to_owned());
    } else {
        record.theme_sight.remove(theme);
    }
    write_theme_sight_locked(locations, &approvals)
}

pub fn read_theme_modules(locations: &Locations) -> Result<ThemeModules, ApprovalsError> {
    theme_modules::read_file(&locations.theme_modules())
        .map_err(|error| ApprovalsError::ThemeModules(Box::new(error)))
}

pub fn record(
    locations: &Locations,
    name: &RepositoryName,
    snapshot: ApprovedRepository,
) -> Result<(), ApprovalsError> {
    snapshot.validate().map_err(ApprovalsError::Invalid)?;
    let _held = lock::acquire(
        &lock::configuration_lock(locations),
        LockPurpose::ConfigurationWrite,
        Wait::Yes,
    )
    .map_err(ApprovalsError::Io)?;
    record_locked(locations, name, snapshot)
}

pub fn clear(locations: &Locations, name: &RepositoryName) -> Result<bool, ApprovalsError> {
    let _held = lock::acquire(
        &lock::configuration_lock(locations),
        LockPurpose::ConfigurationWrite,
        Wait::Yes,
    )
    .map_err(ApprovalsError::Io)?;
    clear_locked(locations, name)
}

/// Caller holds `LockPurpose::ConfigurationWrite`. Writes durably (`0600`); refuses with
/// `ApprovalsError::TooLarge` (writing nothing) above `MAX_APPROVALS_BYTES`—the reader cap—so
/// existing records stay readable.
/// Also refuses with nothing written if approved theme modules cannot be recorded.
pub(crate) fn record_locked(
    locations: &Locations,
    name: &RepositoryName,
    snapshot: ApprovedRepository,
) -> Result<(), ApprovalsError> {
    snapshot.validate().map_err(ApprovalsError::Invalid)?;
    let mut approvals = read(locations)?;
    let before = approvals.clone();
    let approves_modules = !snapshot.theme_modules.is_empty();
    let grants_sight = !snapshot.theme_sight.is_empty();
    approvals.repositories.insert(name.clone(), snapshot);
    if approvals != before {
        let rendered = render(&approvals);
        if u64::try_from(rendered.len()).map_or(true, |length| length > MAX_APPROVALS_BYTES) {
            return Err(ApprovalsError::TooLarge);
        }
        // Ahead of the record they belong to: until that is written, they
        // approve nothing. Entries left of an earlier record approve nothing
        // either, so only approving a module fails with them.
        match write_theme_modules_locked(locations, &approvals) {
            Err(error) if approves_modules => return Err(error),
            _ => {}
        }
        // The grants to see the screen likewise: an entry of no record
        // grants nothing, so only granting one fails without them.
        match write_theme_sight_locked(locations, &approvals) {
            Err(error) if grants_sight => return Err(error),
            _ => {}
        }
        forget_theme_permissions_locked(locations, name)?;
        write_locked(locations, &locations.approvals(), &rendered).map_err(ApprovalsError::Io)?;
    }
    Ok(())
}

/// Caller holds `LockPurpose::ConfigurationWrite`. Removes any stored approval for `name` along
/// with its approved theme modules and screen-sight grants.
/// Writes nothing if no entry existed.
pub(crate) fn clear_locked(
    locations: &Locations,
    name: &RepositoryName,
) -> Result<bool, ApprovalsError> {
    let mut approvals = read(locations)?;
    let removed = approvals.repositories.remove(name).is_some();
    forget_theme_permissions_locked(locations, name)?;
    // An entry that could not be removed belongs to a record that no longer
    // exists, and approves nothing, so it keeps no approval from ending.
    let _ = write_theme_modules_locked(locations, &approvals);
    let _ = write_theme_sight_locked(locations, &approvals);
    if removed {
        write_locked(locations, &locations.approvals(), &render(&approvals))
            .map_err(ApprovalsError::Io)?;
    }
    Ok(removed)
}

/// Caller holds `LockPurpose::ConfigurationWrite`. Syncs approved theme modules to `approvals`
/// durably (`0600`) only when changed; never overwrites a file this version cannot read.
fn write_theme_modules_locked(
    locations: &Locations,
    approvals: &Approvals,
) -> Result<(), ApprovalsError> {
    let modules = ThemeModules::of(approvals);
    if read_theme_modules(locations)? == modules {
        return Ok(());
    }
    let rendered = theme_modules::render(&modules);
    let failed = |error| ApprovalsError::ThemeModules(Box::new(error));
    if u64::try_from(rendered.len()).map_or(true, |length| length > MAX_APPROVALS_BYTES) {
        return Err(failed(ApprovalsError::TooLarge));
    }
    write_locked(locations, &locations.theme_modules(), &rendered)
        .map_err(|error| failed(ApprovalsError::Io(error)))
}

/// Caller holds `LockPurpose::ConfigurationWrite`. Syncs screen-sight grants to `approvals` durably
/// (`0600`) only when changed; never overwrites a file this version cannot read.
fn write_theme_sight_locked(
    locations: &Locations,
    approvals: &Approvals,
) -> Result<(), ApprovalsError> {
    let sight = ThemeSight::of(approvals);
    if read_theme_sight(locations)? == sight {
        return Ok(());
    }
    let rendered = theme_sight::render(&sight);
    let failed = |error| ApprovalsError::ThemeSight(Box::new(error));
    if u64::try_from(rendered.len()).map_or(true, |length| length > MAX_APPROVALS_BYTES) {
        return Err(failed(ApprovalsError::TooLarge));
    }
    write_locked(locations, &locations.theme_sight(), &rendered)
        .map_err(|error| failed(ApprovalsError::Io(error)))
}

/// Write the `rendered` file at `path` whole, durably synced, and owner-only
/// (`0600`). The caller holds [`LockPurpose::ConfigurationWrite`].
fn write_locked(locations: &Locations, path: &Path, rendered: &[u8]) -> io::Result<()> {
    private_files::private_directory(locations.configuration_directory())?;
    private_files::replace_secret(path, rendered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        capabilities::{
            AppCapabilities, AppManifestSummary, HidDeviceCapability, NetworkCapability,
            RepositoryCapabilitySummary, RiskLevel,
        },
        configuration::{self, ChangeError, RepositoryTrust},
    };
    use std::{
        collections::{BTreeMap, BTreeSet},
        fs,
        os::unix::fs::PermissionsExt,
    };

    const COMMIT_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const COMMIT_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn locations() -> (tempfile::TempDir, Locations) {
        let home = tempfile::tempdir().unwrap();
        let locations = Locations::under_home(home.path());
        (home, locations)
    }

    fn sample_profile() -> RepositoryRiskProfile {
        let mut apps = BTreeMap::new();
        apps.insert(
            "notes".to_owned(),
            AppManifestSummary {
                id: "notes".to_owned(),
                title: "Notes".to_owned(),
                background: true,
                open_path: false,
                noninteractive: false,
                capabilities: AppCapabilities {
                    network: NetworkCapability::Domains {
                        domains: vec!["api.example.invalid".to_owned()],
                    },
                    midi: true,
                    recording: false,
                    inspect_desktop: false,
                    control_desktop: false,
                    tray: false,
                    hid: vec![HidDeviceCapability {
                        vendor: 0x1234,
                        product: 0x5678,
                    }],
                    mutator_attention: false,
                    keyring: true,
                    app_ipc: vec!["notes-sync".to_owned()],
                    host_access: false,
                },
            },
        );
        RepositoryCapabilitySummary {
            apps,
            themes: vec!["paper".to_owned(), "slate".to_owned()],
            theme_modules: BTreeMap::new(),
            theme_permissions: Default::default(),
            theme_effects: Default::default(),
            problems: Vec::new(),
        }
        .risk_profile()
    }

    #[test]
    fn theme_permissions_are_private_independent_and_resist_stale_writes() {
        use crate::capabilities::{
            ThemePermission::{self, ReadPointer, ReadScreen},
            ThemePermissions,
        };
        let (_home, locations) = locations();
        let request = ThemeRequest {
            id: "ink".into(),
            source: ThemeSource::Preview {
                repository: RepositoryName::parse("tools").unwrap(),
                commit: "a".repeat(40),
                owner: "c".repeat(32),
                sha256: "b".repeat(64),
            },
            permissions: ThemePermissions(BTreeSet::from([ReadScreen, ReadPointer])),
        };
        let read_back = || theme_permissions::read_under_home(locations.home()).unwrap();
        let save = |seen: &ThemeGrants, allowed: &[ThemePermission]| {
            set_theme_permissions(
                &locations,
                seen,
                ThemeDecision {
                    request: request.clone(),
                    granted: ThemePermissions(allowed.iter().copied().collect()),
                },
            )
        };
        let missing = read_back();
        assert_eq!(missing.decision(&request), None);
        let both = save(&missing, &[ReadScreen, ReadPointer]).unwrap();
        assert_eq!(read_back(), both);
        let path = locations.theme_permissions();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(!locations.approvals().exists());
        assert!(!locations.theme_sight().exists());
        let one = save(&both, &[ReadPointer]).unwrap();
        assert!(one.allows(&request, ReadPointer));
        assert!(!one.allows(&request, ReadScreen));
        assert!(save(&both, &[ReadScreen]).is_err());
        assert_eq!(read_back(), one);
        let none = save(&one, &[]).unwrap();
        assert_eq!(none.decision(&request), Some(&ThemePermissions::default()));
        let renewed = save(&none, &[ReadPointer]).unwrap();
        assert!(save(&one, &[ReadScreen]).is_err());
        assert_eq!(read_back(), renewed);
        seeddesk_atomic_file::write(&path, "malformed").unwrap();
        assert!(theme_permissions::read_under_home(locations.home()).is_err());
        assert!(save(&renewed, &[]).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "malformed");
    }

    #[test]
    fn theme_permissions_end_with_the_external_approval_even_for_the_same_commit() {
        use crate::capabilities::{
            ThemePermission::{ReadPointer, RunModule},
            ThemePermissions,
        };
        let (_home, locations) = locations();
        let name = configuration::add(&locations, "https://example.invalid/themes.git", None)
            .unwrap()
            .name;
        let permissions = ThemePermissions(BTreeSet::from([ReadPointer, RunModule]));
        let mut profile = sample_profile();
        profile
            .theme_permissions
            .insert("paper".into(), permissions.clone());
        let approve = |when| {
            configuration::approve_commit_with_profile(
                &locations,
                &name,
                COMMIT_A,
                &profile,
                &Default::default(),
                when,
            )
            .unwrap()
        };
        let choice = |when, permission| ThemeDecision {
            request: ThemeRequest {
                id: "paper".into(),
                source: ThemeSource::External {
                    repository: name.clone(),
                    commit: COMMIT_A.into(),
                    sha256: "d".repeat(64),
                    approved_unix_ms: when,
                },
                permissions: permissions.clone(),
            },
            granted: ThemePermissions(BTreeSet::from([permission])),
        };
        let read_back = || theme_permissions::read_under_home(locations.home()).unwrap();
        let decide = |when, permission| {
            set_theme_permissions(&locations, &read_back(), choice(when, permission))
        };
        assert!(decide(7, ReadPointer).is_err());
        assert!(approve(7));
        assert!(read_back().decisions().is_empty());
        assert!(decide(7, RunModule).is_err(), "no approved module digest");
        decide(7, ReadPointer).unwrap();
        assert!(approve(8));
        assert!(read_back().decisions().is_empty());
        assert!(decide(7, ReadPointer).is_err());
        decide(8, ReadPointer).unwrap();
        configuration::set_trust(&locations, &name, RepositoryTrust::CoDev, None).unwrap();
        assert!(read_back().decisions().is_empty());
        assert!(decide(8, ReadPointer).is_err());
        let mut co_dev = choice(8, ReadPointer);
        co_dev.request.source = ThemeSource::CoDev {
            repository: name.clone(),
            commit: COMMIT_A.into(),
            sha256: "d".repeat(64),
        };
        set_theme_permissions(&locations, &read_back(), co_dev).unwrap();
        configuration::remove(&locations, &name).unwrap();
        assert!(read_back().decisions().is_empty());
    }

    #[test]
    fn missing_file_reads_empty_and_record_roundtrips_with_private_permissions() {
        let (_home, locations) = locations();
        assert_eq!(read(&locations).unwrap(), Approvals::default());
        let name = RepositoryName::parse("tools").unwrap();
        assert!(!clear(&locations, &name).unwrap());
        assert!(
            !locations.approvals().exists(),
            "clearing a missing entry writes nothing"
        );

        let profile = sample_profile();
        let snapshot = profile
            .approval(COMMIT_A, &Default::default(), 12345)
            .unwrap();
        assert_eq!(snapshot.highest_risk, RiskLevel::NetworkAccess);
        assert_eq!(
            snapshot.themes,
            BTreeSet::from(["paper".to_owned(), "slate".to_owned()])
        );
        record(&locations, &name, snapshot.clone()).unwrap();

        let mode = fs::metadata(locations.approvals())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, private_files::PRIVATE_FILE_MODE);
        let dir_mode = fs::metadata(locations.configuration_directory())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, private_files::PRIVATE_DIRECTORY_MODE);

        let text = fs::read_to_string(locations.approvals()).unwrap();
        assert!(text.contains("\"schema\": 1"), "{text}");
        let loaded = read(&locations).unwrap();
        assert_eq!(loaded.repository(&name), Some(&snapshot));
        assert_eq!(parse(&render(&loaded)).unwrap(), loaded);

        // Pre-existing wider file permissions are replaced with 0600 on rewrite.
        fs::set_permissions(locations.approvals(), fs::Permissions::from_mode(0o644)).unwrap();
        let next = profile
            .approval(COMMIT_B, &Default::default(), 67890)
            .unwrap();
        record(&locations, &name, next.clone()).unwrap();
        let mode_after = fs::metadata(locations.approvals())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode_after, 0o600);
        assert_eq!(read(&locations).unwrap().repository(&name), Some(&next));

        assert!(clear(&locations, &name).unwrap());
        assert_eq!(read(&locations).unwrap(), Approvals::default());
        assert!(!clear(&locations, &name).unwrap());
    }

    #[test]
    fn corrupt_unknown_oversized_and_newer_schema_files_fail_closed_without_overwrite() {
        let (_home, locations) = locations();
        fs::create_dir_all(locations.configuration_directory()).unwrap();
        let name = RepositoryName::parse("tools").unwrap();
        let valid_snapshot = RepositoryRiskProfile::default()
            .approval(COMMIT_A, &Default::default(), 1)
            .unwrap();

        for (raw, check) in [
            ("{ not json", "malformed" as &str),
            (r#"{"schema": 0, "repositories": {}}"#, "malformed"),
            (
                r#"{"schema": 1, "repositories": {}, "extra": true}"#,
                "malformed",
            ),
            (
                &format!(
                    r#"{{"schema": 1, "repositories": {{"tools": {{"commit": "{COMMIT_A}", "highest_risk": "isolated_offline", "approved_unix_ms": 1, "unknown": 1}}}}}}"#
                ),
                "malformed",
            ),
            (
                r#"{"schema": 2, "repositories": {}, "future": []}"#,
                "newer",
            ),
            (
                r#"{"schema": 1, "repositories": {"tools": {"commit": "not-a-sha", "highest_risk": "isolated_offline", "approved_unix_ms": 1}}}"#,
                "invalid",
            ),
            (
                &format!(
                    r#"{{"schema": 1, "repositories": {{"tools": {{"commit": "{COMMIT_A}", "highest_risk": "network_access", "apps": {{"bad": {{"background": false, "capabilities": {{"network": {{"mode": "domains", "domains": ["NOT_A_DOMAIN"]}}}}}}}}, "approved_unix_ms": 1}}}}}}"#
                ),
                "invalid",
            ),
        ] {
            seeddesk_atomic_file::write(locations.approvals(), raw).unwrap();
            let err = read(&locations).unwrap_err();
            match check {
                "malformed" => assert!(matches!(err, ApprovalsError::Malformed(_)), "{raw}: {err}"),
                "newer" => assert!(
                    matches!(err, ApprovalsError::NewerSchema(2)),
                    "{raw}: {err}"
                ),
                "invalid" => assert!(matches!(err, ApprovalsError::Invalid(_)), "{raw}: {err}"),
                _ => unreachable!(),
            }
            assert!(record(&locations, &name, valid_snapshot.clone()).is_err());
            assert!(clear(&locations, &name).is_err());
            assert_eq!(
                fs::read_to_string(locations.approvals()).unwrap(),
                raw,
                "unreadable or newer-schema approvals must never be overwritten"
            );
        }

        let oversized = vec![b' '; (MAX_APPROVALS_BYTES + 1) as usize];
        seeddesk_atomic_file::write(locations.approvals(), &oversized).unwrap();
        assert!(matches!(read(&locations), Err(ApprovalsError::TooLarge)));
    }

    #[test]
    fn a_record_larger_than_its_readers_read_is_refused_and_writes_nothing() {
        let (_home, locations) = locations();
        let tools = RepositoryName::parse("tools").unwrap();
        record(
            &locations,
            &tools,
            sample_profile()
                .approval(COMMIT_A, &Default::default(), 1)
                .unwrap(),
        )
        .unwrap();
        let before = fs::read(locations.approvals()).unwrap();

        // 60 apps, each declaring 32 domains of the longest length allowed.
        let mut apps = BTreeMap::new();
        for app in 0..60 {
            let domains = (0..32)
                .map(|domain| {
                    let first = format!("d{app:02}{domain:02}{}", "x".repeat(58));
                    format!(
                        "{first}.{label}.{label}.{}",
                        "x".repeat(61),
                        label = "x".repeat(63)
                    )
                })
                .collect::<Vec<_>>();
            assert!(domains
                .iter()
                .all(|domain| domain.len()
                    == crate::capabilities::MAX_CAPABILITY_NETWORK_DOMAIN_BYTES));
            let id = format!("app{app:02}");
            apps.insert(
                id.clone(),
                AppManifestSummary {
                    id,
                    title: "Wide".to_owned(),
                    background: false,
                    open_path: false,
                    noninteractive: false,
                    capabilities: AppCapabilities {
                        network: NetworkCapability::Domains { domains },
                        ..AppCapabilities::default()
                    },
                },
            );
        }
        let wide = RepositoryCapabilitySummary {
            apps,
            themes: Vec::new(),
            theme_modules: BTreeMap::new(),
            theme_permissions: Default::default(),
            theme_effects: Default::default(),
            problems: Vec::new(),
        }
        .risk_profile()
        .approval(COMMIT_B, &Default::default(), 2)
        .unwrap();
        let wide_name = RepositoryName::parse("wide").unwrap();
        let refused = record(&locations, &wide_name, wide).unwrap_err();
        assert!(matches!(refused, ApprovalsError::TooLarge), "{refused}");
        assert!(refused.to_string().contains("524288"), "{refused}");
        assert_eq!(fs::read(locations.approvals()).unwrap(), before);
        assert_eq!(read(&locations).unwrap().repositories.len(), 1);
    }

    #[test]
    fn from_profile_rejects_invalid_commit_and_invalid_capabilities() {
        let clean = RepositoryRiskProfile::default();
        assert!(clean.approval("main", &Default::default(), 1).is_err());
        assert!(clean
            .approval(&COMMIT_A.to_uppercase(), &Default::default(), 1)
            .is_err());

        let mut bad_profile = sample_profile();
        bad_profile.apps.get_mut("notes").unwrap().capabilities.hid = vec![HidDeviceCapability {
            vendor: 0,
            product: 1,
        }];
        assert!(bad_profile
            .approval(COMMIT_A, &Default::default(), 1)
            .is_err());
    }

    #[test]
    fn only_an_approval_shown_the_programs_records_them() {
        let home = tempfile::tempdir().unwrap();
        let locations = Locations::under_home(home.path());
        let name = configuration::add(&locations, "https://example.invalid/themes.git", None)
            .unwrap()
            .name;
        let commit = "a".repeat(40);
        let profile = RepositoryCapabilitySummary {
            themes: vec!["neon".to_owned()],
            theme_modules: BTreeMap::from([("neon".to_owned(), "b".repeat(64))]),
            ..Default::default()
        }
        .risk_profile();
        let recorded = || {
            read(&locations)
                .unwrap()
                .repository(&name)
                .unwrap()
                .theme_modules
                .clone()
        };
        assert!(configuration::approve_commit_with_profile(
            &locations,
            &name,
            &commit,
            &profile,
            &Default::default(),
            1
        )
        .unwrap());
        assert_eq!(recorded(), profile.theme_modules);
        // Changing the trust shows nothing, so it approves no program.
        configuration::set_trust(&locations, &name, crate::RepositoryTrust::CoDev, None).unwrap();
        assert!(configuration::set_trust_with_profile(
            &locations,
            &name,
            crate::RepositoryTrust::External,
            Some(&commit),
            Some(&profile),
            2
        )
        .unwrap());
        assert!(recorded().is_empty());
    }

    #[test]
    fn approved_modules_are_kept_in_their_own_file_bound_to_their_record() {
        let (_home, locations) = locations();
        let name = configuration::add(&locations, "https://example.invalid/themes.git", None)
            .unwrap()
            .name;
        let with = RepositoryCapabilitySummary {
            themes: vec!["neon".to_owned()],
            theme_modules: BTreeMap::from([("neon".to_owned(), "b".repeat(64))]),
            ..Default::default()
        }
        .risk_profile();
        let without = with.without_theme_modules();
        let approve = |commit, profile: &RepositoryRiskProfile, now| {
            configuration::approve_commit_with_profile(
                &locations,
                &name,
                commit,
                profile,
                &Default::default(),
                now,
            )
        };
        let approved = || {
            read(&locations)
                .unwrap()
                .repository(&name)
                .map(|record| record.theme_modules.clone())
        };
        let kept = || read_theme_modules(&locations).unwrap().repositories;

        // No module: no file. With one, the record is byte for byte the same.
        approve(COMMIT_A, &without, 1).unwrap();
        assert!(!locations.theme_modules().exists());
        let record = fs::read(locations.approvals()).unwrap();
        approve(COMMIT_A, &with, 1).unwrap();
        assert_eq!(fs::read(locations.approvals()).unwrap(), record);
        assert_eq!(approved(), Some(with.theme_modules.clone()));
        let mode = fs::metadata(locations.theme_modules())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, private_files::PRIVATE_FILE_MODE);

        // Stopped between the two writes of approving a later commit: the
        // modules are written and the record still is the earlier one. No
        // module is approved, the earlier commit's included.
        approve(COMMIT_B, &with, 2).unwrap();
        seeddesk_atomic_file::write(locations.approvals(), &record).unwrap();
        assert_eq!(kept()[&name].commit, COMMIT_B);
        assert_eq!(approved(), Some(BTreeMap::new()));
        // The same when it stopped approving the same commit again.
        approve(COMMIT_A, &with, 3).unwrap();
        seeddesk_atomic_file::write(locations.approvals(), &record).unwrap();
        assert_eq!(kept()[&name].commit, COMMIT_A);
        assert_eq!(approved(), Some(BTreeMap::new()));

        // Withdrawing, changing the trust, removing the repository and
        // approving a commit without programs each leave no entry.
        let approve_again = |now| {
            approve(COMMIT_A, &with, now).unwrap();
            assert!(kept().contains_key(&name));
        };
        approve_again(4);
        approve(COMMIT_B, &without, 5).unwrap();
        assert!(kept().is_empty());
        approve_again(6);
        configuration::set_trust(&locations, &name, RepositoryTrust::External, None).unwrap();
        assert!(kept().is_empty());
        approve_again(7);
        configuration::set_trust_with_profile(
            &locations,
            &name,
            RepositoryTrust::External,
            Some(COMMIT_B),
            Some(&with),
            8,
        )
        .unwrap();
        assert!(kept().is_empty());
        approve_again(9);
        configuration::set_trust(&locations, &name, RepositoryTrust::CoDev, None).unwrap();
        assert!(kept().is_empty());
        configuration::set_trust(&locations, &name, RepositoryTrust::External, None).unwrap();
        approve_again(10);
        configuration::remove(&locations, &name).unwrap();
        assert!(kept().is_empty());
    }

    #[test]
    fn a_grant_to_see_the_screen_is_kept_in_its_own_file_bound_to_its_record() {
        let (_home, locations) = locations();
        let name = configuration::add(&locations, "https://example.invalid/themes.git", None)
            .unwrap()
            .name;
        let profile = RepositoryCapabilitySummary {
            themes: vec!["neon".to_owned(), "dusk".to_owned(), "plain".to_owned()],
            theme_effects: BTreeSet::from(["neon".to_owned(), "dusk".to_owned()]),
            ..Default::default()
        }
        .risk_profile();
        let neon = BTreeSet::from(["neon".to_owned()]);
        let approve = |commit, sighted: &BTreeSet<String>, now| {
            configuration::approve_commit_with_profile(
                &locations, &name, commit, &profile, sighted, now,
            )
        };
        let granted = || {
            read(&locations)
                .unwrap()
                .repository(&name)
                .map(|record| record.theme_sight.clone())
        };
        let kept = || read_theme_sight(&locations).unwrap().repositories;

        // Nothing granted: no file. A grant leaves the record byte for byte
        // the same, and is written owner-only.
        approve(COMMIT_A, &BTreeSet::new(), 1).unwrap();
        assert!(!locations.theme_sight().exists());
        let record = fs::read(locations.approvals()).unwrap();
        approve(COMMIT_A, &neon, 1).unwrap();
        assert_eq!(fs::read(locations.approvals()).unwrap(), record);
        assert_eq!(granted(), Some(neon.clone()));
        let mode = fs::metadata(locations.theme_sight())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, private_files::PRIVATE_FILE_MODE);
        // Only a theme that draws effects may be granted.
        assert!(approve(COMMIT_A, &BTreeSet::from(["plain".to_owned()]), 1).is_err());

        // Stopped between the two writes of approving a later commit: the
        // grant is written ahead of the record, which is still the earlier
        // one, so no theme sees the screen, the earlier one's included.
        approve(COMMIT_B, &neon, 2).unwrap();
        seeddesk_atomic_file::write(locations.approvals(), &record).unwrap();
        assert_eq!(kept()[&name].commit, COMMIT_B);
        assert_eq!(granted(), Some(BTreeSet::new()));

        // Given later and withdrawn: only the current record's entry changes,
        // never the record.
        approve(COMMIT_A, &BTreeSet::new(), 3).unwrap();
        let record = fs::read(locations.approvals()).unwrap();
        set_theme_sight(&locations, &name, "dusk", true).unwrap();
        assert_eq!(granted(), Some(BTreeSet::from(["dusk".to_owned()])));
        set_theme_sight(&locations, &name, "neon", true).unwrap();
        set_theme_sight(&locations, &name, "dusk", false).unwrap();
        assert_eq!(granted(), Some(neon.clone()));
        assert_eq!(kept()[&name].approved_unix_ms, 3);
        assert_eq!(fs::read(locations.approvals()).unwrap(), record);
        // A theme no record approves, or a repository without one, is refused.
        assert!(set_theme_sight(&locations, &name, "other", true).is_err());
        let missing = RepositoryName::parse("missing").unwrap();
        assert!(set_theme_sight(&locations, &missing, "neon", true).is_err());

        // Withdrawing the approval, changing the trust and removing the
        // repository each leave no entry.
        approve(COMMIT_A, &neon, 4).unwrap();
        configuration::set_trust(&locations, &name, RepositoryTrust::External, None).unwrap();
        assert!(kept().is_empty());
        approve(COMMIT_A, &neon, 5).unwrap();
        configuration::set_trust(&locations, &name, RepositoryTrust::CoDev, None).unwrap();
        assert!(kept().is_empty());
        configuration::set_trust(&locations, &name, RepositoryTrust::External, None).unwrap();
        approve(COMMIT_A, &neon, 6).unwrap();
        assert!(kept().contains_key(&name));
        configuration::remove(&locations, &name).unwrap();
        assert!(kept().is_empty());
    }

    #[test]
    fn an_unreadable_sight_file_grants_nothing_and_is_never_overwritten() {
        let (_home, locations) = locations();
        let name = configuration::add(&locations, "https://example.invalid/themes.git", None)
            .unwrap()
            .name;
        let profile = RepositoryRiskProfile {
            theme_effects: BTreeSet::from(["paper".to_owned()]),
            ..sample_profile()
        };
        let paper = BTreeSet::from(["paper".to_owned()]);
        let approve = |commit, sighted: &BTreeSet<String>, now| {
            configuration::approve_commit_with_profile(
                &locations, &name, commit, &profile, sighted, now,
            )
        };
        approve(COMMIT_A, &paper, 1).unwrap();
        for raw in ["{ not json", r#"{"schema": 2, "repositories": {}}"#] {
            seeddesk_atomic_file::write(locations.theme_sight(), raw).unwrap();
            assert!(read_theme_sight(&locations).is_err());
            let read_record = read(&locations).unwrap();
            assert!(read_record
                .repository(&name)
                .unwrap()
                .theme_sight
                .is_empty());
            assert!(!approved_theme_sight(
                Some(COMMIT_A),
                read_record.repository(&name),
                "paper"
            ));
            // A grant cannot be recorded, so nothing is; everything else goes on.
            assert!(approve(COMMIT_B, &paper, 2).is_err());
            assert!(set_theme_sight(&locations, &name, "paper", true).is_err());
            approve(COMMIT_B, &BTreeSet::new(), 2).unwrap();
            assert_eq!(
                read(&locations).unwrap().repository(&name).unwrap().commit,
                COMMIT_B
            );
            assert_eq!(
                fs::read_to_string(locations.theme_sight()).unwrap(),
                raw,
                "never overwritten"
            );
        }
    }

    #[test]
    fn an_unreadable_module_file_approves_no_module_and_changes_nothing_else() {
        let (_home, locations) = locations();
        let name = configuration::add(&locations, "https://example.invalid/themes.git", None)
            .unwrap()
            .name;
        let with = RepositoryRiskProfile {
            theme_modules: BTreeMap::from([("paper".to_owned(), "b".repeat(64))]),
            ..sample_profile()
        };
        let approve = |commit, profile: &RepositoryRiskProfile, now| {
            configuration::approve_commit_with_profile(
                &locations,
                &name,
                commit,
                profile,
                &Default::default(),
                now,
            )
        };
        approve(COMMIT_A, &with, 1).unwrap();
        let record = fs::read(locations.approvals()).unwrap();
        for raw in ["{ not json", r#"{"schema": 2, "repositories": {}}"#] {
            seeddesk_atomic_file::write(locations.theme_modules(), raw).unwrap();
            assert!(read_theme_modules(&locations).is_err());
            let read_record = read(&locations).unwrap();
            let read_record = read_record.repository(&name).unwrap();
            assert!(read_record.theme_modules.is_empty());
            assert!(installed_build_may_run(
                Some(COMMIT_A),
                Some(read_record),
                "notes",
                COMMIT_A,
                &read_record.apps["notes"]
            ));
            // Approving a program cannot be recorded, so nothing is.
            let refused = approve(COMMIT_B, &with, 2).unwrap_err();
            assert!(refused.to_string().contains("approved theme programs"));
            assert_eq!(fs::read(locations.approvals()).unwrap(), record);
            // Everything else goes on.
            approve(COMMIT_B, &with.without_theme_modules(), 2).unwrap();
            assert_eq!(
                read(&locations).unwrap().repository(&name).unwrap().commit,
                COMMIT_B
            );
            configuration::set_trust(&locations, &name, RepositoryTrust::External, None).unwrap();
            assert_eq!(read(&locations).unwrap().repository(&name), None);
            approve(COMMIT_A, &with.without_theme_modules(), 1).unwrap();
            assert_eq!(
                fs::read_to_string(locations.theme_modules()).unwrap(),
                raw,
                "never overwritten"
            );
        }
    }

    #[test]
    fn approve_commit_with_profile_and_trust_transitions_keep_config_and_approvals_in_sync() {
        let (_home, locations) = locations();
        let external = configuration::add(&locations, "https://example.invalid/ext.git", None)
            .unwrap()
            .name;
        let co_dev = configuration::add_with_trust(
            &locations,
            "https://example.invalid/own.git",
            None,
            RepositoryTrust::CoDev,
        )
        .unwrap()
        .name;
        let missing = RepositoryName::parse("missing").unwrap();
        let profile = sample_profile();

        assert!(!configuration::approve_commit_with_profile(
            &locations,
            &co_dev,
            COMMIT_A,
            &profile,
            &Default::default(),
            10
        )
        .unwrap());
        assert!(!configuration::approve_commit_with_profile(
            &locations,
            &missing,
            COMMIT_A,
            &profile,
            &Default::default(),
            10
        )
        .unwrap());
        assert!(!locations.approvals().exists());

        assert!(configuration::approve_commit_with_profile(
            &locations,
            &external,
            COMMIT_A,
            &profile,
            &Default::default(),
            100
        )
        .unwrap());
        assert_eq!(
            configuration::read(&locations)
                .unwrap()
                .repository(&external)
                .unwrap()
                .approved_commit
                .as_deref(),
            Some(COMMIT_A)
        );
        let saved = read(&locations).unwrap();
        let approved = saved.repository(&external).unwrap();
        assert_eq!(approved.commit, COMMIT_A);
        assert_eq!(approved.approved_unix_ms, 100);
        assert_eq!(approved.highest_risk, RiskLevel::NetworkAccess);
        assert!(approved.apps.contains_key("notes"));
        assert!(approved.themes.contains("paper"));

        seeddesk_atomic_file::write(locations.approvals(), "{ corrupt").unwrap();
        let refused = configuration::approve_commit_with_profile(
            &locations,
            &external,
            COMMIT_B,
            &profile,
            &Default::default(),
            200,
        )
        .unwrap_err();
        assert!(matches!(refused, ChangeError::Io(_)), "{refused:?}");
        assert_eq!(
            configuration::read(&locations)
                .unwrap()
                .repository(&external)
                .unwrap()
                .approved_commit
                .as_deref(),
            Some(COMMIT_A),
            "app-repositories.json must not change when approvals write fails"
        );
        fs::remove_file(locations.approvals()).unwrap();
        assert!(configuration::approve_commit_with_profile(
            &locations,
            &external,
            COMMIT_A,
            &profile,
            &Default::default(),
            100
        )
        .unwrap());

        assert!(
            configuration::set_trust(&locations, &external, RepositoryTrust::CoDev, None).unwrap()
        );
        assert_eq!(read(&locations).unwrap().repository(&external), None);
        assert_eq!(
            configuration::read(&locations)
                .unwrap()
                .repository(&external)
                .unwrap()
                .approved_commit,
            None
        );

        assert!(configuration::set_trust_with_profile(
            &locations,
            &external,
            RepositoryTrust::External,
            Some(COMMIT_B),
            Some(&profile),
            300,
        )
        .unwrap());
        assert_eq!(
            configuration::read(&locations)
                .unwrap()
                .repository(&external)
                .unwrap()
                .approved_commit
                .as_deref(),
            Some(COMMIT_B)
        );
        assert_eq!(
            read(&locations)
                .unwrap()
                .repository(&external)
                .unwrap()
                .commit,
            COMMIT_B
        );

        assert!(
            configuration::set_trust(&locations, &external, RepositoryTrust::External, None)
                .unwrap()
        );
        assert_eq!(read(&locations).unwrap().repository(&external), None);

        assert!(configuration::approve_commit_with_profile(
            &locations,
            &external,
            COMMIT_B,
            &profile,
            &Default::default(),
            400
        )
        .unwrap());
        assert!(read(&locations).unwrap().repository(&external).is_some());
        assert!(configuration::remove(&locations, &external).unwrap());
        assert_eq!(read(&locations).unwrap().repository(&external), None);
    }
}
