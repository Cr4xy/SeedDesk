use super::*;
use crate::chat_range::RepositoryGit;
use std::process::{Command, Output};

struct MergeFixture {
    temporary: tempfile::TempDir,
    shared: PathBuf,
}

impl MergeFixture {
    fn new() -> (Self, String) {
        let temporary = tempfile::tempdir().unwrap();
        let shared = temporary.path().join(".git/seeddesk");
        let fixture = Self { temporary, shared };
        fixture.git(&["init", "-q"]);
        fs::create_dir_all(&fixture.shared).unwrap();
        fixture.write("item.txt", "base\n");
        let base = fixture.commit();
        (fixture, base)
    }

    fn repo(&self) -> &Path {
        self.temporary.path()
    }

    fn reader(&self) -> RepositoryGit {
        RepositoryGit::at(self.repo())
    }

    fn command(&self, args: &[&str]) -> Output {
        Command::new("git")
            .arg("-C")
            .arg(self.repo())
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .env("GIT_EDITOR", "true")
            .output()
            .unwrap()
    }

    fn git(&self, args: &[&str]) -> String {
        let output = self.command(args);
        assert!(
            output.status.success(),
            "{:?}: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn write(&self, name: &str, body: &str) {
        seeddesk_atomic_file::write(self.repo().join(name), body).unwrap();
    }

    fn commit(&self) -> String {
        self.git(&["add", "--all"]);
        self.git(&["commit", "-qm", "fixture"]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn start_merge(&self, merge: Merge<'_>) -> Attempt {
        start(&self.reader(), &self.shared, merge).unwrap()
    }

    fn run_merge(&self, merge: Merge<'_>) -> bool {
        let incoming = merge.incoming;
        let reader = self.reader();
        let attempt = start(&reader, &self.shared, merge).unwrap();
        let ok = self
            .command(&["merge", "--no-edit", incoming])
            .status
            .success();
        attempt.finish(&reader, ok).unwrap();
        ok
    }

    fn records<T: serde::de::DeserializeOwned>(&self, kind: &str) -> Vec<T> {
        fs::read_dir(self.shared.join(DIRECTORY_NAME).join(kind))
            .unwrap()
            .map(|entry| read_document(&entry.unwrap().path()).unwrap())
            .collect()
    }
}

#[test]
fn a_clean_merge_records_both_change_sets_and_its_result() {
    let (fixture, base) = MergeFixture::new();
    fixture.write("incoming.txt", "incoming\n");
    let incoming = fixture.commit();
    fixture.git(&["reset", "--hard", &base]);
    fixture.write("ours.txt", "ours\n");
    let before = fixture.commit();
    assert!(fixture.run_merge(Merge {
        source: Source::Proposal,
        chat: Some("chat"),
        proposal: Some("proposal"),
        before: &before,
        incoming: &incoming,
    }));
    let rows: Vec<AttemptRecord> = fixture.records("attempts");
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.outcome, Outcome::Clean);
    assert_eq!(
        row.resulting_commit.as_deref(),
        Some(fixture.git(&["rev-parse", "HEAD"]).as_str())
    );
    assert!(row.conflict_paths.as_ref().unwrap().is_empty());
    let changes = row.changes.as_ref().unwrap();
    assert_eq!(changes.bases, [base]);
    assert_eq!(changes.ours, BTreeSet::from(["ours.txt".to_owned()]));
    assert_eq!(changes.theirs, BTreeSet::from(["incoming.txt".to_owned()]));
    assert_eq!(row.incident, incident(&incoming, &before).unwrap());
}

#[test]
fn conflicts_are_complete_and_resolution_survives_a_recorder_restart() {
    let (fixture, _) = MergeFixture::new();
    let names: Vec<String> = (0..30)
        .map(|i| format!("file-{i}\twith\nwhitespace.txt"))
        .collect();
    let write_all = |body: &str| {
        for name in &names {
            fixture.write(name, body);
        }
        fixture.commit()
    };
    let base = write_all("base\n");
    let incoming = write_all("incoming\n");
    fixture.git(&["reset", "--hard", &base]);
    let before = write_all("ours\n");
    assert!(!fixture.run_merge(Merge {
        source: Source::Chat,
        chat: Some("chat"),
        proposal: None,
        before: &before,
        incoming: &incoming,
    }));
    let rows: Vec<AttemptRecord> = fixture.records("attempts");
    assert_eq!(rows[0].outcome, Outcome::Conflicted);
    assert_eq!(
        rows[0].conflict_paths.as_ref().unwrap(),
        &names.iter().cloned().collect()
    );
    observe_chat(&fixture.reader(), &fixture.shared, "chat", &before).unwrap();
    assert!(fixture.records::<Resolution>("resolutions").is_empty());
    let resolved = write_all("both intents\n");
    // No in-memory attempt survives; a replacement host reads the pointer.
    observe_chat(&fixture.reader(), &fixture.shared, "chat", &resolved).unwrap();
    observe_chat(&fixture.reader(), &fixture.shared, "chat", &resolved).unwrap();
    let resolutions: Vec<Resolution> = fixture.records("resolutions");
    assert_eq!(resolutions.len(), 1);
    assert_eq!(
        resolutions[0].containing_commit.as_deref(),
        Some(resolved.as_str())
    );
    assert_eq!(resolutions[0].incident, rows[0].incident);
    assert_eq!(resolutions[0].outcome, "resolved");
}

#[test]
fn an_aborted_conflict_is_not_reported_as_resolved() {
    let (fixture, base) = MergeFixture::new();
    fixture.write("item.txt", "incoming\n");
    let incoming = fixture.commit();
    fixture.git(&["reset", "--hard", &base]);
    fs::remove_file(fixture.repo().join("item.txt")).unwrap();
    let before = fixture.commit();
    assert!(!fixture.run_merge(Merge {
        source: Source::Chat,
        chat: Some("chat"),
        proposal: None,
        before: &before,
        incoming: &incoming,
    }));
    let attempts: Vec<AttemptRecord> = fixture.records("attempts");
    assert_eq!(
        attempts[0].conflict_paths.as_ref().unwrap(),
        &BTreeSet::from(["item.txt".to_owned()])
    );
    fixture.git(&["merge", "--abort"]);
    observe_chat(&fixture.reader(), &fixture.shared, "chat", &before).unwrap();
    let resolutions: Vec<Resolution> = fixture.records("resolutions");
    assert_eq!(resolutions[0].outcome, "aborted");
    assert!(resolutions[0].containing_commit.is_none());
}

#[test]
fn an_interrupted_attempt_remains_unknown_and_parallel_writers_keep_every_attempt() {
    let (fixture, base) = MergeFixture::new();
    fixture.write("item.txt", "incoming\n");
    let incoming = fixture.commit();
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                fixture.start_merge(Merge {
                    source: Source::Canonical,
                    chat: None,
                    proposal: None,
                    before: &base,
                    incoming: &incoming,
                });
            });
        }
    });
    let rows: Vec<AttemptRecord> = fixture.records("attempts");
    assert_eq!(rows.len(), 8);
    assert_eq!(
        rows.iter()
            .map(|r| &r.attempt)
            .collect::<BTreeSet<_>>()
            .len(),
        8
    );
    assert!(rows
        .iter()
        .all(|r| r.outcome == Outcome::Started && r.conflict_paths.is_none()));
}

#[test]
fn a_symlinked_history_is_refused_without_writing_through_it() {
    let temporary = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), temporary.path().join(DIRECTORY_NAME)).unwrap();
    assert!(directory(temporary.path()).is_err());
    assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
}
