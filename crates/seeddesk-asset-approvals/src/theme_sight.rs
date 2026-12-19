//! The format of the file naming the themes the person let see the screen:
//! `~/.config/seeddesk/app-repository-theme-sight.json`, beside the approvals
//! record ([`crate::approvals`]).
//!
//! ```json
//! {
//!   "schema": 1,
//!   "repositories": {
//!     "tools": {
//!       "commit": "<commit>",
//!       "approved_unix_ms": 1790000000000,
//!       "themes": ["paper"]
//!     }
//!   }
//! }
//! ```
//!
//! A theme from an external repository draws blind: none of its materials is
//! handed what is drawn under it or told where the pointer is. `themes`
//! names the approved themes the person let see the screen all the same.
//! An entry belongs to one record of the approvals file: it grants something
//! only while that file keeps, for the same repository, a record of the same
//! commit approved at the same moment that approves every theme it names
//! ([`crate::Approvals::with_theme_sight`]). It is a file of its own so the
//! approvals record stays what every SeedDesk reads, and so nothing about it
//! decides whether an app runs: without this file, or with one this version
//! cannot read, no external theme sees the screen and nothing else changes.
//!
//! It is written ahead of the record it belongs to, so a SeedDesk that stops
//! in between leaves an entry of no record, which grants nothing.

use crate::{
    approvals::{read_bounded, Approvals, ApprovalsError},
    is_valid_commit,
    name::RepositoryName,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

pub const THEME_SIGHT_SCHEMA: u32 = 1;

pub const THEME_SIGHT_FILE: &str = "app-repository-theme-sight.json";

pub const THEME_SIGHT_UNDER_HOME: &str = ".config/seeddesk/app-repository-theme-sight.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryThemeSight {
    pub commit: String,
    pub approved_unix_ms: u64,
    pub themes: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThemeSight {
    pub repositories: BTreeMap<RepositoryName, RepositoryThemeSight>,
}

impl ThemeSight {
    #[must_use]
    pub fn of(approvals: &Approvals) -> Self {
        Self {
            repositories: approvals
                .repositories
                .iter()
                .filter(|(_, record)| !record.theme_sight.is_empty())
                .map(|(name, record)| {
                    (
                        name.clone(),
                        RepositoryThemeSight {
                            commit: record.commit.clone(),
                            approved_unix_ms: record.approved_unix_ms,
                            themes: record.theme_sight.clone(),
                        },
                    )
                })
                .collect(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema: u32,
    repositories: BTreeMap<RepositoryName, RepositoryThemeSight>,
}

#[derive(Deserialize)]
struct Schema {
    schema: u32,
}

/// Missing files grant nothing; unreadable or newer-schema files return an error (bounded/opened
/// like approvals), which readers treat as no grant.
pub fn read_file(path: &Path) -> Result<ThemeSight, ApprovalsError> {
    match read_bounded(path)? {
        Some(bytes) => parse(&bytes),
        None => Ok(ThemeSight::default()),
    }
}

pub fn read_under_home(home: &Path) -> Result<ThemeSight, ApprovalsError> {
    read_file(&home.join(THEME_SIGHT_UNDER_HOME))
}

pub fn parse(bytes: &[u8]) -> Result<ThemeSight, ApprovalsError> {
    let malformed = |error: serde_json::Error| ApprovalsError::Malformed(error.to_string());
    let schema: Schema = serde_json::from_slice(bytes).map_err(malformed)?;
    if schema.schema > THEME_SIGHT_SCHEMA {
        return Err(ApprovalsError::NewerSchema(schema.schema));
    }
    if schema.schema != THEME_SIGHT_SCHEMA {
        return Err(ApprovalsError::Malformed(format!(
            "format {} is not one SeedDesk wrote",
            schema.schema
        )));
    }
    let document: Document = serde_json::from_slice(bytes).map_err(malformed)?;
    for (name, entry) in &document.repositories {
        if !is_valid_commit(&entry.commit) {
            return Err(ApprovalsError::Invalid(format!(
                "“{name}”: an approved commit is written as the commit's full name, 40 or 64 lowercase hexadecimal digits"
            )));
        }
    }
    Ok(ThemeSight {
        repositories: document.repositories,
    })
}

pub fn render(sight: &ThemeSight) -> Vec<u8> {
    let document = Document {
        schema: THEME_SIGHT_SCHEMA,
        repositories: sight.repositories.clone(),
    };
    let mut bytes = serde_json::to_vec_pretty(&document).expect("theme sight is plain data");
    bytes.push(b'\n');
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{approved_theme_sight, ApprovedRepository, RiskLevel};

    const COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn approvals() -> Approvals {
        let record = ApprovedRepository::new(
            COMMIT,
            RiskLevel::IsolatedOffline,
            BTreeMap::new(),
            BTreeSet::from(["paper".to_owned(), "ink".to_owned()]),
            7,
        )
        .unwrap();
        Approvals {
            repositories: BTreeMap::from([(RepositoryName::parse("tools").unwrap(), record)]),
        }
    }

    fn sight() -> ThemeSight {
        ThemeSight {
            repositories: BTreeMap::from([(
                RepositoryName::parse("tools").unwrap(),
                RepositoryThemeSight {
                    commit: COMMIT.to_owned(),
                    approved_unix_ms: 7,
                    themes: BTreeSet::from(["paper".to_owned()]),
                },
            )]),
        }
    }

    fn granted(sight: &ThemeSight) -> BTreeSet<String> {
        approvals().with_theme_sight(sight).repositories[&RepositoryName::parse("tools").unwrap()]
            .theme_sight
            .clone()
    }

    #[test]
    fn an_entry_grants_only_the_record_it_belongs_to() {
        assert_eq!(granted(&sight()), BTreeSet::from(["paper".to_owned()]));
        let changed = |change: &dyn Fn(&mut RepositoryThemeSight)| {
            let mut sight = sight();
            change(sight.repositories.values_mut().next().unwrap());
            sight
        };
        for (what, other) in [
            ("commit", changed(&|entry| entry.commit = OTHER.to_owned())),
            ("moment", changed(&|entry| entry.approved_unix_ms = 8)),
            (
                "a theme the record does not approve",
                changed(&|entry| {
                    entry.themes.insert("dusk".to_owned());
                }),
            ),
            (
                "repository",
                ThemeSight {
                    repositories: sight()
                        .repositories
                        .into_values()
                        .map(|entry| (RepositoryName::parse("other").unwrap(), entry))
                        .collect(),
                },
            ),
            ("missing", ThemeSight::default()),
        ] {
            assert!(granted(&other).is_empty(), "{what}");
        }
        let attached = approvals().with_theme_sight(&sight());
        assert_eq!(ThemeSight::of(&attached), sight());
        let detached = attached.with_theme_sight(&ThemeSight::default());
        assert_eq!(detached, approvals());
        assert_eq!(ThemeSight::of(&detached), ThemeSight::default());
    }

    #[test]
    fn a_grant_holds_only_for_the_approved_commit_the_list_and_the_record_give() {
        let attached = approvals().with_theme_sight(&sight());
        let record = attached.named("tools");
        assert!(approved_theme_sight(Some(COMMIT), record, "paper"));
        assert!(!approved_theme_sight(Some(COMMIT), record, "ink"));
        assert!(!approved_theme_sight(Some(OTHER), record, "paper"));
        assert!(!approved_theme_sight(None, record, "paper"));
        assert!(!approved_theme_sight(Some("HEAD"), record, "paper"));
        assert!(!approved_theme_sight(Some(COMMIT), None, "paper"));
        // A record read without its sight file grants nothing.
        assert!(!approved_theme_sight(
            Some(COMMIT),
            approvals().named("tools"),
            "paper"
        ));
    }

    #[test]
    fn a_written_file_reads_back_and_anything_else_is_an_error() {
        let written = render(&sight());
        assert_eq!(parse(&written).unwrap(), sight());
        let written = String::from_utf8(written).unwrap();
        for (from, to) in [
            ("\"schema\": 1", "\"schema\": 0"),
            ("\"schema\": 1", "\"schema\": 1, \"extra\": 1"),
            (
                "\"approved_unix_ms\": 7",
                "\"approved_unix_ms\": 7, \"extra\": 1",
            ),
            ("\"approved_unix_ms\": 7,", ""),
            (COMMIT, "main"),
            ("\"tools\"", "\"../tools\""),
            ("\"paper\"", "7"),
        ] {
            let bad = written.replace(from, to);
            assert_ne!(bad, written, "{from}");
            assert!(parse(bad.as_bytes()).is_err(), "{bad}");
        }
        assert!(matches!(
            parse(written.replace("\"schema\": 1", "\"schema\": 2").as_bytes()),
            Err(ApprovalsError::NewerSchema(2))
        ));
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(THEME_SIGHT_UNDER_HOME);
        assert_eq!(read_under_home(home.path()).unwrap(), ThemeSight::default());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&path, &written).unwrap();
        assert_eq!(read_under_home(home.path()).unwrap(), sight());
        assert!(path.ends_with(THEME_SIGHT_FILE));
        seeddesk_atomic_file::write(
            &path,
            vec![b' '; crate::approvals::MAX_APPROVALS_BYTES as usize + 1],
        )
        .unwrap();
        assert!(matches!(
            read_under_home(home.path()),
            Err(ApprovalsError::TooLarge)
        ));
    }
}
