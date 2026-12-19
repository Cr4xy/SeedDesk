//! The format of the file naming the theme programs the person approved:
//! `~/.config/seeddesk/app-repository-theme-modules.json`, beside the
//! approvals record ([`crate::approvals`]).
//!
//! ```json
//! {
//!   "schema": 1,
//!   "repositories": {
//!     "tools": {
//!       "commit": "<commit>",
//!       "approved_unix_ms": 1790000000000,
//!       "modules": {"paper": "<SHA-256>"}
//!     }
//!   }
//! }
//! ```
//!
//! `modules` names, for each approved theme bringing a WebAssembly module,
//! the SHA-256 of the module the person was shown before approving. An entry
//! belongs to one record of the approvals file: it approves something only
//! while that file keeps, for the same repository, a record of the same
//! commit approved at the same moment
//! ([`crate::Approvals::with_theme_modules`]). It is a file of its own so the
//! approvals record stays what every SeedDesk reads, and so nothing about it
//! decides whether an app runs: without this file, or with one this version
//! cannot read, no external theme's module runs and nothing else changes.
//!
//! It is written ahead of the record it belongs to, so a SeedDesk that stops
//! in between leaves an entry of no record, which approves nothing.

use crate::{
    approvals::{read_bounded, Approvals, ApprovalsError},
    is_valid_commit,
    name::RepositoryName,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

pub const THEME_MODULES_SCHEMA: u32 = 1;

pub const THEME_MODULES_FILE: &str = "app-repository-theme-modules.json";

pub const THEME_MODULES_UNDER_HOME: &str = ".config/seeddesk/app-repository-theme-modules.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryThemeModules {
    pub commit: String,
    pub approved_unix_ms: u64,
    pub modules: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThemeModules {
    pub repositories: BTreeMap<RepositoryName, RepositoryThemeModules>,
}

impl ThemeModules {
    #[must_use]
    pub fn of(approvals: &Approvals) -> Self {
        Self {
            repositories: approvals
                .repositories
                .iter()
                .filter(|(_, record)| !record.theme_modules.is_empty())
                .map(|(name, record)| {
                    (
                        name.clone(),
                        RepositoryThemeModules {
                            commit: record.commit.clone(),
                            approved_unix_ms: record.approved_unix_ms,
                            modules: record.theme_modules.clone(),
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
    repositories: BTreeMap<RepositoryName, RepositoryThemeModules>,
}

#[derive(Deserialize)]
struct Schema {
    schema: u32,
}

pub fn is_module_digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn validate(modules: &BTreeMap<String, String>) -> Result<(), String> {
    match modules
        .iter()
        .find(|(_, module)| !is_module_digest(module))
    {
        Some((theme, _)) => Err(format!(
            "“{theme}”: an approved module is written as its SHA-256, 64 lowercase hexadecimal digits"
        )),
        None => Ok(()),
    }
}

pub fn read_file(path: &Path) -> Result<ThemeModules, ApprovalsError> {
    match read_bounded(path)? {
        Some(bytes) => parse(&bytes),
        None => Ok(ThemeModules::default()),
    }
}

pub fn read_under_home(home: &Path) -> Result<ThemeModules, ApprovalsError> {
    read_file(&home.join(THEME_MODULES_UNDER_HOME))
}

pub fn parse(bytes: &[u8]) -> Result<ThemeModules, ApprovalsError> {
    let malformed = |error: serde_json::Error| ApprovalsError::Malformed(error.to_string());
    let schema: Schema = serde_json::from_slice(bytes).map_err(malformed)?;
    if schema.schema > THEME_MODULES_SCHEMA {
        return Err(ApprovalsError::NewerSchema(schema.schema));
    }
    if schema.schema != THEME_MODULES_SCHEMA {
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
        validate(&entry.modules)
            .map_err(|problem| ApprovalsError::Invalid(format!("“{name}”: {problem}")))?;
    }
    Ok(ThemeModules {
        repositories: document.repositories,
    })
}

pub fn render(modules: &ThemeModules) -> Vec<u8> {
    let document = Document {
        schema: THEME_MODULES_SCHEMA,
        repositories: modules.repositories.clone(),
    };
    let mut bytes = serde_json::to_vec_pretty(&document).expect("theme modules are plain data");
    bytes.push(b'\n');
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ApprovedRepository, RiskLevel};
    use std::collections::BTreeSet;

    const COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn approvals() -> Approvals {
        let record = ApprovedRepository::new(
            COMMIT,
            RiskLevel::IsolatedOffline,
            BTreeMap::new(),
            BTreeSet::from(["paper".to_owned()]),
            7,
        )
        .unwrap();
        Approvals {
            repositories: BTreeMap::from([(RepositoryName::parse("tools").unwrap(), record)]),
        }
    }

    fn modules() -> ThemeModules {
        ThemeModules {
            repositories: BTreeMap::from([(
                RepositoryName::parse("tools").unwrap(),
                RepositoryThemeModules {
                    commit: COMMIT.to_owned(),
                    approved_unix_ms: 7,
                    modules: BTreeMap::from([("paper".to_owned(), "c".repeat(64))]),
                },
            )]),
        }
    }

    fn approved(modules: &ThemeModules) -> BTreeMap<String, String> {
        approvals().with_theme_modules(modules).repositories
            [&RepositoryName::parse("tools").unwrap()]
            .theme_modules
            .clone()
    }

    #[test]
    fn an_entry_approves_only_the_record_it_belongs_to() {
        assert_eq!(
            approved(&modules()),
            BTreeMap::from([("paper".to_owned(), "c".repeat(64))])
        );
        let changed = |change: &dyn Fn(&mut RepositoryThemeModules)| {
            let mut modules = modules();
            change(modules.repositories.values_mut().next().unwrap());
            modules
        };
        for (what, other) in [
            ("commit", changed(&|entry| entry.commit = OTHER.to_owned())),
            ("moment", changed(&|entry| entry.approved_unix_ms = 8)),
            (
                "theme",
                changed(&|entry| {
                    entry.modules.insert("ink".to_owned(), "d".repeat(64));
                }),
            ),
            (
                "repository",
                ThemeModules {
                    repositories: modules()
                        .repositories
                        .into_values()
                        .map(|entry| (RepositoryName::parse("other").unwrap(), entry))
                        .collect(),
                },
            ),
            ("missing", ThemeModules::default()),
        ] {
            assert!(approved(&other).is_empty(), "{what}");
        }
        let attached = approvals().with_theme_modules(&modules());
        assert_eq!(ThemeModules::of(&attached), modules());
        let detached = attached.with_theme_modules(&ThemeModules::default());
        assert_eq!(detached, approvals());
        assert_eq!(ThemeModules::of(&detached), ThemeModules::default());
    }

    #[test]
    fn a_written_file_reads_back_and_anything_else_is_an_error() {
        let written = render(&modules());
        assert_eq!(parse(&written).unwrap(), modules());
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
            (&*"c".repeat(64), &*"c".repeat(63)),
            (&*"c".repeat(64), &*"C".repeat(64)),
            (&*"c".repeat(64), &*"g".repeat(64)),
            (&*"c".repeat(64), ""),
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
        let path = home.path().join(THEME_MODULES_UNDER_HOME);
        assert_eq!(
            read_under_home(home.path()).unwrap(),
            ThemeModules::default()
        );
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&path, &written).unwrap();
        assert_eq!(read_under_home(home.path()).unwrap(), modules());
        assert!(path.ends_with(THEME_MODULES_FILE));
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
