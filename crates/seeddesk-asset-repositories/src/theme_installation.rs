//! Durable source-attempt metadata for repository themes. The complete theme
//! data lives in the UI-owned catalogue, independently of app installations.

use crate::{
    lock::{HeldLock, LockPurpose},
    Locations, RepositoryName,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    path::PathBuf,
};

pub const THEME_HOLDER: &str = "user-themes";
pub const MAX_RECORD_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_REPOSITORIES: usize = crate::configuration::MAX_REPOSITORIES;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeAttempt {
    /// Digest of the manifest and theme source object identities.
    pub inputs: String,
    /// Absent for valid data, bounded to 1024 bytes for rejected data.
    pub problem: Option<String>,
    /// Retry operational failures; source-format refusals stay cached.
    #[serde(default)]
    pub retry: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryThemes {
    pub commit: String,
    pub validator: String,
    pub assets: BTreeMap<String, ThemeAttempt>,
    /// Discovery errors, including a damaged manifest that hides its kind.
    pub problems: Vec<String>,
    /// Installed themes re-checked under a validator other than Self::validator, by theme id (exact
    /// commit and validator passed).
    /// A kept theme is re-read only when either differs.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub kept: BTreeMap<String, KeptTheme>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeptTheme {
    pub commit: String,
    pub validator: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub schema: u32,
    pub repositories: BTreeMap<RepositoryName, RepositoryThemes>,
    /// The published theme preview last checked against its repositories'
    /// trust, so that a pass reads its bundles again only when the preview,
    /// a repository's trust or the build changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<CheckedPreview>,
    /// Why the installation pass ended the last theme preview, reported with
    /// its repository's status until Try publishes another preview or the
    /// repository leaves the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_preview: Option<EndedPreview>,
}
impl Default for Record {
    fn default() -> Self {
        Self {
            schema: 1,
            repositories: BTreeMap::new(),
            preview: None,
            ended_preview: None,
        }
    }
}

/// A theme preview the installation pass ended: the repository its theme
/// came from and what the person is told, at most 1024 bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EndedPreview {
    pub repository: RepositoryName,
    pub message: String,
}

/// One published theme preview, checked: its document's SHA-256 and, by
/// theme reference, the validator each bundle it shows passed. A bundle that
/// could not be read is not named, so it alone is looked at again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckedPreview {
    pub digest: String,
    pub bundles: BTreeMap<String, String>,
}

pub fn record_path(locations: &Locations) -> PathBuf {
    locations.store().join(".theme-installations.json")
}

pub fn read(locations: &Locations) -> Result<Record, String> {
    let file = match fs::File::open(record_path(locations)) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Record::default()),
        Err(e) => return Err(e.to_string()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_RECORD_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    parse(&bytes)
}

pub fn parse(bytes: &[u8]) -> Result<Record, String> {
    if bytes.len() > MAX_RECORD_BYTES {
        return Err("The theme installation record exceeds 2 MiB.".into());
    }
    let record: Record = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    validate(&record)?;
    Ok(record)
}

fn validate(record: &Record) -> Result<(), String> {
    if record.schema != 1 {
        return Err("The theme installation record has an unsupported format.".into());
    }
    if record.repositories.len() > MAX_REPOSITORIES {
        return Err("The theme installation record has too many repositories.".into());
    }
    if let Some(preview) = &record.preview {
        if preview.digest.len() != 64
            || !preview
                .digest
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            || preview.bundles.len() > 128
            || preview.bundles.iter().any(|(reference, validator)| {
                reference.is_empty() || reference.len() > 256 || validator.len() > 128
            })
        {
            return Err("The theme installation record has invalid preview metadata.".into());
        }
    }
    if record
        .ended_preview
        .as_ref()
        .is_some_and(|ended| ended.message.is_empty() || ended.message.len() > 1024)
    {
        return Err("The theme installation record has an invalid ended preview.".into());
    }
    for repo in record.repositories.values() {
        if !valid_commit(&repo.commit)
            || repo.validator.len() > 128
            || repo.assets.len() > 128
            || repo.problems.len() > 4096
        {
            return Err("The theme installation record has invalid source metadata.".into());
        }
        if repo.kept.len() > 128
            || repo.kept.iter().any(|(id, kept)| {
                !crate::assets::valid_theme_id(id)
                    || !valid_commit(&kept.commit)
                    || kept.validator.len() > 128
            })
        {
            return Err("The theme installation record has invalid kept theme metadata.".into());
        }
        if repo.problems.iter().any(|problem| problem.len() > 1024)
            || repo.assets.iter().any(|(id, attempt)| {
                !crate::assets::valid_theme_id(id)
                    || attempt.inputs.len() != 64
                    || !attempt
                        .inputs
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                    || attempt.problem.as_ref().is_some_and(|p| p.len() > 1024)
            })
        {
            return Err("The theme installation record has invalid package metadata.".into());
        }
    }
    Ok(())
}

pub fn valid_commit(commit: &str) -> bool {
    commit.len() == 40
        && commit
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn write(locations: &Locations, record: &Record, held: &HeldLock) -> io::Result<()> {
    if held.purpose() != LockPurpose::Installation {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Theme installation needs the installation lock.",
        ));
    }
    validate(record).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let mut bytes = serde_json::to_vec(record)?;
    bytes.push(b'\n');
    if bytes.len() > MAX_RECORD_BYTES {
        // Source identities are the useful cache. Large diagnostics must not
        // prevent retaining them or hold an already removed repository alive.
        let mut compact = record.clone();
        for repository in compact.repositories.values_mut() {
            repository.problems.truncate(16);
            for problem in &mut repository.problems {
                *problem = crate::bounded_text(problem, 256);
            }
            for attempt in repository.assets.values_mut() {
                if let Some(problem) = &mut attempt.problem {
                    *problem = crate::bounded_text(problem, 256);
                }
            }
        }
        bytes = serde_json::to_vec(&compact)?;
        bytes.push(b'\n');
        if bytes.len() > MAX_RECORD_BYTES {
            for repository in compact.repositories.values_mut() {
                repository.problems = if repository.problems.is_empty() {
                    vec![]
                } else {
                    vec![
                        "Theme package errors were shortened to keep the source cache bounded."
                            .into(),
                    ]
                };
                for attempt in repository.assets.values_mut() {
                    if attempt.problem.is_some() {
                        attempt.problem = Some(
                            "The theme source was refused; its detailed error was shortened."
                                .into(),
                        );
                    }
                }
            }
            bytes = serde_json::to_vec(&compact)?;
            bytes.push(b'\n');
        }
    }
    if bytes.len() > MAX_RECORD_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The theme installation record exceeds 2 MiB.",
        ));
    }
    let mut replacing = seeddesk_atomic_file::Replacing::create_with_parent_directories(
        record_path(locations),
        None,
        false,
    )?;
    replacing.write_all(&bytes)?;
    replacing.commit_synced_with_ancestors()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn large_diagnostics_compact_without_losing_source_cache_entries() {
        let home = tempfile::tempdir().unwrap();
        let locations = Locations::under_home(home.path());
        let held = crate::lock::acquire(
            &crate::lock::installation_lock(&locations),
            LockPurpose::Installation,
            crate::lock::Wait::Yes,
        )
        .unwrap()
        .unwrap();
        let mut record = Record::default();
        for repository in 0..MAX_REPOSITORIES {
            record.repositories.insert(
                RepositoryName::parse(&format!("assets-{repository}")).unwrap(),
                RepositoryThemes {
                    commit: "a".repeat(40),
                    validator: "test".into(),
                    assets: (0..128)
                        .map(|id| {
                            (
                                format!("theme-{id}"),
                                ThemeAttempt {
                                    inputs: "b".repeat(64),
                                    problem: Some("problem ".repeat(128)),
                                    retry: false,
                                },
                            )
                        })
                        .collect(),
                    problems: vec!["problem ".repeat(128); 128],
                    kept: BTreeMap::new(),
                },
            );
        }
        write(&locations, &record, &held).unwrap();
        let restored = read(&locations).unwrap();
        assert_eq!(restored.repositories.len(), MAX_REPOSITORIES);
        for repository in restored.repositories.values() {
            assert_eq!(repository.assets.len(), 128);
            assert!(repository
                .assets
                .values()
                .all(|attempt| attempt.inputs == "b".repeat(64) && attempt.problem.is_some()));
        }
        assert!(fs::metadata(record_path(&locations)).unwrap().len() <= MAX_RECORD_BYTES as u64);
    }

    #[test]
    fn kept_themes_and_the_checked_preview_round_trip_and_are_validated() {
        let home = tempfile::tempdir().unwrap();
        let locations = Locations::under_home(home.path());
        let held = crate::lock::acquire(
            &crate::lock::installation_lock(&locations),
            LockPurpose::Installation,
            crate::lock::Wait::Yes,
        )
        .unwrap()
        .unwrap();
        let name = RepositoryName::parse("assets").unwrap();
        let repository = RepositoryThemes {
            commit: "a".repeat(40),
            kept: BTreeMap::from([(
                "paper".into(),
                KeptTheme {
                    commit: "c".repeat(40),
                    validator: "v".repeat(64),
                },
            )]),
            ..Default::default()
        };
        let record = Record {
            schema: 1,
            repositories: BTreeMap::from([(name.clone(), repository.clone())]),
            preview: Some(CheckedPreview {
                digest: "d".repeat(64),
                bundles: BTreeMap::from([("repository:assets:paper".into(), "v".repeat(64))]),
            }),
            ended_preview: Some(EndedPreview {
                repository: name.clone(),
                message: "paper: The theme preview was ended.".into(),
            }),
        };
        write(&locations, &record, &held).unwrap();
        assert_eq!(read(&locations).unwrap(), record);

        // Without them, the record is written as before they existed.
        let plain = Record {
            schema: 1,
            repositories: BTreeMap::from([(
                name.clone(),
                RepositoryThemes {
                    kept: BTreeMap::new(),
                    ..repository.clone()
                },
            )]),
            preview: None,
            ended_preview: None,
        };
        write(&locations, &plain, &held).unwrap();
        let written = fs::read_to_string(record_path(&locations)).unwrap();
        assert!(
            !written.contains("kept") && !written.contains("preview"),
            "{written}"
        );

        let refused = |record: &Record| validate(record).unwrap_err();
        let empty_message = Record {
            ended_preview: Some(EndedPreview {
                repository: name.clone(),
                message: String::new(),
            }),
            ..plain.clone()
        };
        assert!(refused(&empty_message).contains("ended preview"));
        let with_kept = |kept: KeptTheme| Record {
            schema: 1,
            repositories: BTreeMap::from([(
                name.clone(),
                RepositoryThemes {
                    kept: BTreeMap::from([("paper".into(), kept)]),
                    ..repository.clone()
                },
            )]),
            preview: None,
            ended_preview: None,
        };
        assert!(refused(&with_kept(KeptTheme {
            commit: "short".into(),
            validator: String::new(),
        }))
        .contains("kept theme"));
        assert!(refused(&with_kept(KeptTheme {
            commit: "c".repeat(40),
            validator: "v".repeat(129),
        }))
        .contains("kept theme"));
        let mut bad_id = with_kept(KeptTheme::default());
        bad_id.repositories.get_mut(&name).unwrap().kept = BTreeMap::from([(
            "Not An Id".into(),
            KeptTheme {
                commit: "c".repeat(40),
                validator: String::new(),
            },
        )]);
        assert!(refused(&bad_id).contains("kept theme"));
        for digest in ["D".repeat(64), "d".repeat(63)] {
            let preview = Record {
                preview: Some(CheckedPreview {
                    digest,
                    bundles: BTreeMap::new(),
                }),
                ..plain.clone()
            };
            assert!(refused(&preview).contains("preview"));
        }
        let long = Record {
            preview: Some(CheckedPreview {
                digest: "d".repeat(64),
                bundles: BTreeMap::from([("repository:assets:paper".into(), "v".repeat(129))]),
            }),
            ..plain.clone()
        };
        assert!(refused(&long).contains("preview"));
    }

    #[test]
    fn metadata_is_separate_from_application_ownership_and_written_under_its_lock() {
        let home = tempfile::tempdir().unwrap();
        let locations = Locations::under_home(home.path());
        let held = crate::lock::acquire(
            &crate::lock::installation_lock(&locations),
            LockPurpose::Installation,
            crate::lock::Wait::Yes,
        )
        .unwrap()
        .unwrap();
        let mut record = Record::default();
        record.repositories.insert(
            RepositoryName::parse("assets").unwrap(),
            RepositoryThemes {
                commit: "a".repeat(40),
                validator: "test".into(),
                assets: BTreeMap::from([(
                    "paper".into(),
                    ThemeAttempt {
                        inputs: "b".repeat(64),
                        problem: Some("Invalid update".into()),
                        retry: false,
                    },
                )]),
                problems: vec![],
                kept: BTreeMap::new(),
            },
        );
        write(&locations, &record, &held).unwrap();
        assert_eq!(read(&locations).unwrap(), record);
        assert!(crate::installation::recorded(&locations)
            .unwrap()
            .is_empty());
        assert_ne!(THEME_HOLDER, crate::installation::INSTALLATION_HOLDER);
        assert!(parse(b"{\"schema\":2,\"repositories\":{}}").is_err());
        assert!(parse(&vec![b' '; MAX_RECORD_BYTES + 1]).is_err());
    }
}
