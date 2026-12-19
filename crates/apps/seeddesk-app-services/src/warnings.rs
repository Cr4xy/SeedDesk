//! What an app is still warning the desktop about.
//!
//! SeedDesk's warning triangle is a list of things that are **still true**. An
//! app puts rows on it by stating, in one document of its own, everything it is
//! currently warning about; it takes a row off by stating the document again
//! without it. The document outlives the app, so a row stands whether or not
//! the app that raised it is running. "Warnings" in `docs/agents/reference/APPS.md` is the
//! contract; [`WarningList`] is the one writer of it every app uses.
//!
//! The document lives at a fixed place below the session home, named for the
//! app's catalog identity. That is SeedDesk's own path rather than an
//! XDG-configurable one: the desktop joins it to the home directory itself, so
//! an app that honoured `XDG_STATE_HOME` here would be writing somewhere nobody
//! reads.
//!
//! The desktop answers in a second document, beside the first, when the person
//! deletes one of an app's rows. Most apps never need to read it, because the
//! concern behind the row is still true; an app whose row *is* the concern
//! reads it with [`WarningList::dismissed`].

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::saved::{self, Format, Saved};

/// Where the desktop looks, below the session home.
const DIRECTORY: &str = ".local/state/seeddesk/warnings";
/// Where it states, beside them, which rows the person deleted.
const DISMISSED_DIRECTORY: &str = "dismissed";
const SCHEMA: u32 = 1;
/// Desktop rejects documents exceeding this row count whole.
pub const MAX_WARNINGS: usize = 32;
/// The largest document the desktop reads. One larger is refused whole as
/// well, and rather than write a document that would take every row with it,
/// [`WarningList::publish`] says so and leaves the previous one standing.
pub const MAX_DOCUMENT_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Press {
    #[default]
    Open,
    /// Delete the row, the way its close mark does. Only for a row whose
    /// seeing is all the dealing with it there is; the app hears of it through
    /// [`WarningList::dismissed`].
    Dismiss,
}

impl Press {
    fn is_open(&self) -> bool {
        *self == Self::Open
    }
}

/// Desktop rejects documents with unknown fields whole.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Warning {
    /// Which concern of this app the row is. Two rows sharing a key are one.
    pub key: String,
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// The second, counted from the Unix epoch, the row starts standing at;
    /// none for a concern that is true now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_after: Option<i64>,
    #[serde(skip_serializing_if = "Press::is_open")]
    pub press: Press,
    /// Section name for app_activation (lowercase ASCII letters, digits, hyphens).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
}

impl Warning {
    pub fn new(
        key: impl Into<String>,
        title: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            key: key.into(),
            title: title.into(),
            detail: detail.into(),
            ..Self::default()
        }
    }
}

#[derive(Serialize)]
struct Document<'a> {
    schema: u32,
    warnings: &'a [Warning],
}

const FORMAT: Format = Format::versioned("schema", SCHEMA, MAX_DOCUMENT_BYTES as u64).expendable();

/// The desktop's dismissal document. Fields this build does not know are read
/// past: it is the desktop's document, and a later desktop may say more.
#[derive(Serialize, Deserialize)]
struct Dismissals {
    #[serde(default)]
    dismissed: Vec<String>,
}

impl Saved for Dismissals {
    const FORMAT: Format = FORMAT;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WarningList {
    document: PathBuf,
    dismissed: PathBuf,
}

impl WarningList {
    #[must_use]
    pub fn below(home: &Path, application: &str) -> Self {
        debug_assert!(
            is_catalog_identity(application),
            "a warnings document is named for a catalog identity, not {application:?}"
        );
        let directory = home.join(DIRECTORY);
        let name = format!("{application}.json");
        Self {
            dismissed: directory.join(DISMISSED_DIRECTORY).join(&name),
            document: directory.join(name),
        }
    }

    #[must_use]
    pub fn for_session(application: &str) -> Option<Self> {
        crate::homes::session_home().map(|home| Self::below(&home, application))
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.document
    }

    pub fn document(warnings: &[Warning]) -> Result<String, String> {
        let warnings = &warnings[..warnings.len().min(MAX_WARNINGS)];
        let encoded = serde_json::to_string_pretty(&Document {
            schema: SCHEMA,
            warnings,
        })
        .map_err(|error| format!("cannot state these warnings: {error}"))?;
        if encoded.len() > MAX_DOCUMENT_BYTES {
            return Err(format!(
                "these warnings take {} bytes, more than the desktop reads",
                encoded.len()
            ));
        }
        Ok(encoded)
    }

    /// State exactly these rows, replacing whatever was stated before, unless
    /// that is already what the document says. An empty list is how every row
    /// is cleared. Answers whether anything was written.
    ///
    /// The comparison is against the file rather than against what this
    /// process last wrote, so an app restarted after a crash reconciles with
    /// whatever it finds, and an app whose two halves both publish costs the
    /// desktop — which reads every document about once a second — nothing
    /// while neither has anything new to say.
    ///
    /// The document is written beside itself and renamed into place, because a
    /// document caught half-written is refused by the desktop — which would be
    /// the safety net doing the work that being correct is supposed to do.
    ///
    /// # Errors
    /// When the rows are more than the desktop reads, or the directory cannot
    /// be made or the document written.
    pub fn publish(&self, warnings: &[Warning]) -> Result<bool, String> {
        let wanted = Self::document(warnings)?;
        if saved::read_bounded(&self.document, FORMAT.max_bytes())
            .is_ok_and(|current| current.is_some_and(|current| current == wanted.as_bytes()))
        {
            return Ok(false);
        }
        saved::write_whole(&self.document, wanted.as_bytes(), FORMAT)?;
        Ok(true)
    }

    /// Keys dismissed by the user and still held by the desktop; missing/unreadable file or stopped
    /// desktop yields empty (never an instruction to restore a row).
    #[must_use]
    pub fn dismissed(&self) -> Vec<String> {
        saved::Document::<Dismissals>::at(&self.dismissed)
            .load()
            .ok()
            .flatten()
            .map(|document| document.dismissed)
            .unwrap_or_default()
    }
}

/// Whether `application` can name only a document inside the directory, by
/// the desktop's own rule for the identities it reads documents for.
fn is_catalog_identity(application: &str) -> bool {
    !application.is_empty()
        && application.len() <= 64
        && !application.bytes().all(|byte| byte == b'.')
        && application.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_' | b'.')
        })
}

#[cfg(test)]
mod tests {
    use super::{is_catalog_identity, Press, Warning, WarningList, MAX_WARNINGS};
    use crate::test_support::Directory;
    use std::path::{Path, PathBuf};

    fn parsed(warnings: &[Warning]) -> serde_json::Value {
        serde_json::from_str(&WarningList::document(warnings).expect("a document"))
            .expect("valid JSON")
    }

    #[test]
    fn the_documents_are_where_the_desktop_looks_for_this_app() {
        let list = WarningList::below(Path::new("/home/somebody"), "stopwatch");
        assert_eq!(
            list.path(),
            Path::new("/home/somebody/.local/state/seeddesk/warnings/stopwatch.json")
        );
        assert_eq!(
            list.dismissed,
            PathBuf::from("/home/somebody/.local/state/seeddesk/warnings/dismissed/stopwatch.json")
        );
    }

    #[test]
    fn a_row_states_the_section_a_press_opens_only_when_it_names_one() {
        let plain = Warning::new("offline", "Not on any network", "");
        let pointed = Warning {
            section: Some("network".to_owned()),
            ..plain.clone()
        };
        let document = parsed(&[plain, pointed]);
        assert_eq!(document["warnings"][0].get("section"), None);
        assert_eq!(document["warnings"][1]["section"], "network");
    }

    #[test]
    fn nothing_to_warn_about_is_an_empty_list_rather_than_no_document() {
        assert_eq!(
            parsed(&[]),
            serde_json::json!({"schema": 1, "warnings": []})
        );
    }

    /// The desktop refuses a document with any field it does not know, so a
    /// row states only the fields it has something to say in.
    #[test]
    fn a_row_states_only_what_it_has_something_to_say_in() {
        let plain = Warning::new("unsaved", "Two notes are not backed up yet", "");
        let due = Warning {
            show_after: Some(1_755_468_000),
            ..Warning::new(
                "plants-1",
                "The plants need water",
                "Last watered yesterday",
            )
        };
        let reminder = Warning {
            press: Press::Dismiss,
            ..Warning::new(
                "reminder-1",
                "The break reminder went off",
                "Press to clear",
            )
        };
        assert_eq!(
            parsed(&[plain, due, reminder]),
            serde_json::json!({"schema": 1, "warnings": [
                {"key": "unsaved", "title": "Two notes are not backed up yet"},
                {"key": "plants-1", "title": "The plants need water",
                 "detail": "Last watered yesterday", "show_after": 1_755_468_000},
                {"key": "reminder-1", "title": "The break reminder went off",
                 "detail": "Press to clear", "press": "dismiss"},
            ]})
        );
    }

    #[test]
    fn more_rows_than_the_desktop_reads_are_cut_rather_than_refused_whole() {
        let many = (0..MAX_WARNINGS + 8)
            .map(|index| Warning::new(format!("k{index}"), "t", ""))
            .collect::<Vec<_>>();
        let document = parsed(&many);
        let rows = document["warnings"].as_array().expect("rows");
        assert_eq!(rows.len(), MAX_WARNINGS);
        assert_eq!(rows[0]["key"], "k0", "the first ones are the ones kept");
    }

    #[test]
    fn a_document_larger_than_the_desktop_reads_is_not_written() {
        let scratch = Directory::new("warnings-oversized");
        let list = WarningList::below(&scratch.path, "fixture-app");
        assert!(list
            .publish(&[Warning::new("k", "Kept", "")])
            .expect("a write"));
        let huge = (0..MAX_WARNINGS)
            .map(|index| Warning::new(format!("k{index}"), "t", "d".repeat(4096)))
            .collect::<Vec<_>>();
        assert!(list.publish(&huge).is_err());
        let standing = std::fs::read_to_string(list.path()).expect("the document");
        assert!(
            standing.contains("Kept"),
            "the previous rows go on standing: {standing}"
        );
    }

    #[test]
    fn the_document_is_written_once_and_then_only_when_it_changes() {
        let scratch = Directory::new("warnings-publish");
        let list = WarningList::below(&scratch.path, "stopwatch");
        let running = [Warning::new("stopwatch-running", "Still running", "")];

        assert!(list.publish(&running).expect("a write"));
        assert!(
            !list.publish(&running).expect("no write"),
            "nothing changed, so nothing is written"
        );
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(list.path()).expect("the document")).unwrap();
        assert_eq!(written["warnings"][0]["key"], "stopwatch-running");

        assert!(list.publish(&[]).expect("a write"));
        let cleared: serde_json::Value =
            serde_json::from_slice(&std::fs::read(list.path()).expect("the document")).unwrap();
        assert_eq!(cleared, serde_json::json!({"schema": 1, "warnings": []}));

        let mut leavings = std::fs::read_dir(list.path().parent().expect("a directory"))
            .expect("the directory")
            .map(|entry| entry.expect("an entry").file_name())
            .collect::<Vec<_>>();
        leavings.sort();
        assert_eq!(
            leavings,
            ["stopwatch.json"],
            "nothing half-written is left beside it"
        );
    }

    #[test]
    fn the_desktop_says_which_rows_were_deleted() {
        let scratch = Directory::new("warnings-dismissed");
        let list = WarningList::below(&scratch.path, "stopwatch");
        assert!(
            list.dismissed().is_empty(),
            "no document is nothing deleted"
        );

        let dismissed = ".local/state/seeddesk/warnings/dismissed/stopwatch.json";
        scratch.write(dismissed, r#"{"schema":1,"dismissed":["reminder-1"]}"#);
        assert_eq!(list.dismissed(), ["reminder-1"]);

        scratch.write(dismissed, r#"{"schema":1,"dismissed":["a"],"later":true}"#);
        assert_eq!(list.dismissed(), ["a"], "a later desktop may say more");

        for unusable in [r#"{"schema":2,"dismissed":["a"]}"#, "{", ""] {
            scratch.write(dismissed, unusable);
            assert!(
                list.dismissed().is_empty(),
                "a document this app cannot read deletes nothing: {unusable:?}"
            );
        }
    }

    #[test]
    fn a_document_is_named_only_for_a_catalog_identity() {
        for identity in ["stopwatch", "task-manager", "fixture_app", "a.b"] {
            assert!(is_catalog_identity(identity), "{identity}");
        }
        for refused in ["", ".", "..", "../x", "a/b", "Upper", &"x".repeat(65)] {
            assert!(!is_catalog_identity(refused), "{refused:?}");
        }
    }
}
