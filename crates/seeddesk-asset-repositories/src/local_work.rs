//! Work that exists only in a clone, and the person's word that removing the
//! repository may delete it.
//!
//! A clone's branches can hold commits its remote never received: work the
//! Merge Manager landed while **Push landed work to origin** is off, and the
//! branches of chats whose work never landed. Retiring the clone deletes
//! them for good, so retirement ([`crate::holds::retire_unless_held`]) first
//! counts the commits reachable from a local branch and from no
//! remote-tracking ref ([`measure`]) and goes ahead only when there are none,
//! or when the person confirmed deleting each of them: the branch tips they
//! confirmed ([`confirm`]) reach every such commit. A commit that appears
//! after the confirmation, a landing say, keeps the clone until the person
//! confirms again. Remote-tracking refs a fetch has not brought up to date
//! make the count too large, never too small.
//!
//! The confirmation, and what the last refused retirement found, are the
//! repository's removal record, `.removals/<name>.json` in the store, written
//! under the clone's [`LockPurpose::HoldsChange`] lock as retirement reads
//! it. Adding a repository of that name again forgets the record
//! ([`forget`]), so a confirmation never outlives the removal it was given
//! for.

use crate::{
    locations::Locations,
    lock::{self, LockPurpose, Wait},
    name::RepositoryName,
    private_files,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
    process::{Command, Stdio},
};

pub const REMOVAL_SCHEMA: u32 = 1;

/// The most branch tips a record keeps: far more branches than a clone has,
/// and few enough for its record to stay small.
pub const MAX_TIPS: usize = 16_384;

const MAX_RECORD_BYTES: u64 = 1024 * 1024;

/// What of a clone's history exists only on this computer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalWork {
    /// How many commits a local branch reaches that no remote-tracking ref
    /// does.
    pub commits: u64,
    /// Every local branch's tip, each commit once, sorted: confirming these
    /// confirms every one of those commits.
    pub tips: Vec<String>,
}

/// What the person confirmed, and what retirement last refused, for a
/// repository taken off the list.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemovalRecord {
    pub schema: u32,
    /// The branch tips whose history the person agreed to delete with the
    /// clone.
    #[serde(default)]
    pub confirmed: Vec<String>,
    /// What the last retirement found that the confirmation did not cover:
    /// every commit only this computer has, and the tips that reach them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<LocalWork>,
}

/// Count local commits not reached by remote-tracking refs or `confirmed` tips, and list local
/// branch tips; missing `.git` yields empty, while unreadable clones error so they are kept.
/// Runs Git isolated from user/system config, hooks, fsmonitor, optional locks, prompts, and parent
/// repos because chats write in the clone's Git folder.
pub fn measure(locations: &Locations, clone: &Path, confirmed: &[String]) -> io::Result<LocalWork> {
    match fs::symlink_metadata(clone.join(".git")) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(LocalWork::default()),
        Err(error) => return Err(error),
        Ok(metadata) if !metadata.is_dir() => {
            return Err(io::Error::other(
                "the clone's .git is not a folder, so SeedDesk cannot tell what only it holds",
            ))
        }
        Ok(_) => {}
    }
    let tips = branch_tips(locations, clone)?;
    let commits = count_unreached(locations, clone, confirmed)?;
    Ok(LocalWork { commits, tips })
}

fn branch_tips(locations: &Locations, clone: &Path) -> io::Result<Vec<String>> {
    let output = git(locations, clone)
        .args(["for-each-ref", "--format=%(objectname)", "refs/heads/"])
        .stdin(Stdio::null())
        .output()?;
    let stdout = succeeded(output, "for-each-ref")?;
    let mut tips = stdout
        .lines()
        .map(str::trim)
        .filter(|tip| !tip.is_empty())
        .map(|tip| {
            is_object_name(tip)
                .then(|| tip.to_owned())
                .ok_or_else(|| io::Error::other("Git named a branch tip that is not a commit"))
        })
        .collect::<io::Result<Vec<_>>>()?;
    tips.sort();
    tips.dedup();
    if tips.len() > MAX_TIPS {
        return Err(io::Error::other(format!(
            "the clone has more than {MAX_TIPS} branches, more than SeedDesk keeps track of"
        )));
    }
    Ok(tips)
}

/// How many commits a local branch reaches that neither a remote-tracking
/// ref nor one of `confirmed` does. A confirmed tip Git no longer has
/// reaches nothing.
fn count_unreached(locations: &Locations, clone: &Path, confirmed: &[String]) -> io::Result<u64> {
    let mut child = git(locations, clone)
        .args([
            "rev-list",
            "--count",
            "--ignore-missing",
            "--branches",
            "--not",
            "--remotes",
            "--stdin",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    {
        // Git reads all of its input before it answers, and its answer is
        // one line, so writing everything first cannot stall it.
        let mut stdin = child.stdin.take().expect("stdin is piped");
        for tip in confirmed.iter().filter(|tip| is_object_name(tip)) {
            stdin.write_all(format!("^{tip}\n").as_bytes())?;
        }
    }
    let stdout = succeeded(child.wait_with_output()?, "rev-list")?;
    stdout
        .trim()
        .parse()
        .map_err(|_| io::Error::other("Git did not answer how many commits it counted"))
}

fn git(locations: &Locations, clone: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("--no-optional-locks")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
        ])
        .arg("-C")
        .arg(clone)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .env("GIT_CEILING_DIRECTORIES", locations.store())
        .env("LC_ALL", "C");
    for inherited in [
        "GIT_CONFIG_SYSTEM",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
    ] {
        command.env_remove(inherited);
    }
    command
}

fn succeeded(output: std::process::Output, what: &str) -> io::Result<String> {
    if output.status.success() {
        return String::from_utf8(output.stdout)
            .map_err(|_| io::Error::other(format!("git {what} answered in no text")));
    }
    let said = String::from_utf8_lossy(&output.stderr);
    let said = said.trim();
    Err(io::Error::other(if said.is_empty() {
        format!("git {what} exited with {}", output.status)
    } else {
        format!("git {what}: {}", crate::bounded_text(said, 400))
    }))
}

fn is_object_name(text: &str) -> bool {
    matches!(text.len(), 40 | 64)
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The removal record of `name`, if there is one SeedDesk can read. One it
/// cannot read confirms nothing.
pub fn read(locations: &Locations, name: &RepositoryName) -> Option<RemovalRecord> {
    let mut bytes = Vec::new();
    fs::File::open(locations.removal_record(name))
        .ok()?
        .take(MAX_RECORD_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    serde_json::from_slice::<RemovalRecord>(&bytes)
        .ok()
        .filter(|record| record.schema == REMOVAL_SCHEMA)
}

/// The names that have a removal record, whether or not it can be read.
pub fn recorded(locations: &Locations) -> io::Result<Vec<RepositoryName>> {
    let entries = match fs::read_dir(locations.removals()) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let mut names = Vec::new();
    for entry in entries {
        let leaf = entry?.file_name();
        if let Some(name) = leaf
            .to_str()
            .and_then(|leaf| leaf.strip_suffix(".json"))
            .and_then(|name| RepositoryName::parse(name).ok())
        {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

/// Record that the person agreed to delete the history `tips` reach with the
/// clone of `name`, beside what they confirmed before. Forgets the last
/// refusal: the next retirement looks again.
pub fn confirm(locations: &Locations, name: &RepositoryName, tips: &[String]) -> io::Result<()> {
    let _held = lock::acquire(
        &lock::holds_lock(locations, name),
        LockPurpose::HoldsChange,
        Wait::Yes,
    )?;
    let mut record = read(locations, name).unwrap_or_default();
    record.schema = REMOVAL_SCHEMA;
    record
        .confirmed
        .extend(tips.iter().filter(|tip| is_object_name(tip)).cloned());
    record.confirmed.sort();
    record.confirmed.dedup();
    if record.confirmed.len() > MAX_TIPS {
        return Err(io::Error::other(format!(
            "more than {MAX_TIPS} branch tips to remember"
        )));
    }
    record.refused = None;
    write(locations, name, &record)
}

/// Forget the removal record of `name`, as adding a repository of that name
/// does.
pub fn forget(locations: &Locations, name: &RepositoryName) -> io::Result<()> {
    let _held = lock::acquire(
        &lock::holds_lock(locations, name),
        LockPurpose::HoldsChange,
        Wait::Yes,
    )?;
    forget_locked(locations, name)
}

/// [`forget`], for a caller that holds the clone's holds lock.
pub(crate) fn forget_locked(locations: &Locations, name: &RepositoryName) -> io::Result<()> {
    match fs::remove_file(locations.removal_record(name)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Record what a refused retirement found, keeping the confirmation, for a
/// caller that holds the clone's holds lock. A record SeedDesk cannot read,
/// a newer one say, is left as it is.
pub(crate) fn refuse_locked(
    locations: &Locations,
    name: &RepositoryName,
    found: LocalWork,
) -> io::Result<()> {
    let path = locations.removal_record(name);
    let mut record = match read(locations, name) {
        Some(record) => record,
        None if fs::symlink_metadata(&path).is_ok() => return Ok(()),
        None => RemovalRecord {
            schema: REMOVAL_SCHEMA,
            ..RemovalRecord::default()
        },
    };
    if record.refused.as_ref() == Some(&found) {
        return Ok(());
    }
    record.refused = Some(found);
    write(locations, name, &record)
}

fn write(locations: &Locations, name: &RepositoryName, record: &RemovalRecord) -> io::Result<()> {
    private_files::private_directory(&locations.removals())?;
    let mut bytes = serde_json::to_vec_pretty(record).expect("a removal record is plain data");
    bytes.push(b'\n');
    private_files::replace(&locations.removal_record(name), &bytes, true)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::process::Command;

    #[track_caller]
    pub(crate) fn run(directory: &Path, arguments: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(directory)
            .args(arguments)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn setup() -> (
        tempfile::TempDir,
        Locations,
        RepositoryName,
        std::path::PathBuf,
    ) {
        let home = tempfile::tempdir().unwrap();
        let locations = Locations::under_home(home.path());
        let name = RepositoryName::parse("apps").unwrap();
        let remote = home.path().join("remote.git");
        fs::create_dir_all(&remote).unwrap();
        run(
            &remote,
            &["init", "--quiet", "--bare", "--initial-branch=main"],
        );
        let clone = locations.clone_directory(&name);
        fs::create_dir_all(&clone).unwrap();
        run(&clone, &["init", "--quiet", "--initial-branch=main"]);
        run(
            &clone,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        run(
            &clone,
            &["commit", "--quiet", "--allow-empty", "-m", "first"],
        );
        run(&clone, &["push", "--quiet", "origin", "main"]);
        run(&clone, &["fetch", "--quiet", "origin"]);
        (home, locations, name, clone)
    }

    #[test]
    fn a_pushed_clone_holds_nothing_of_its_own() {
        let (_home, locations, _name, clone) = setup();
        let found = measure(&locations, &clone, &[]).unwrap();
        assert_eq!(found.commits, 0);
        assert_eq!(found.tips, [run(&clone, &["rev-parse", "HEAD"])]);
    }

    #[test]
    fn commits_on_any_local_branch_that_no_remote_has_are_counted() {
        let (_home, locations, _name, clone) = setup();
        run(
            &clone,
            &["commit", "--quiet", "--allow-empty", "-m", "landed"],
        );
        run(&clone, &["branch", "mutator/chat", "HEAD~1"]);
        run(&clone, &["checkout", "--quiet", "mutator/chat"]);
        run(
            &clone,
            &["commit", "--quiet", "--allow-empty", "-m", "a chat's"],
        );
        run(
            &clone,
            &["commit", "--quiet", "--allow-empty", "-m", "a chat's too"],
        );
        let found = measure(&locations, &clone, &[]).unwrap();
        assert_eq!(found.commits, 3);
        assert_eq!(found.tips.len(), 2);

        assert_eq!(measure(&locations, &clone, &found.tips).unwrap().commits, 0);
        run(
            &clone,
            &["commit", "--quiet", "--allow-empty", "-m", "later"],
        );
        assert_eq!(measure(&locations, &clone, &found.tips).unwrap().commits, 1);
        // A tip Git does not have reaches nothing.
        assert_eq!(
            measure(&locations, &clone, &[commit('a')]).unwrap().commits,
            4
        );
    }

    fn commit(ch: char) -> String {
        ch.to_string().repeat(40)
    }

    #[test]
    fn a_folder_without_git_holds_nothing_and_one_git_cannot_read_is_an_error() {
        let (_home, locations, name, clone) = setup();
        let plain = locations.store().join("plain");
        fs::create_dir_all(&plain).unwrap();
        assert_eq!(
            measure(&locations, &plain, &[]).unwrap(),
            LocalWork::default()
        );
        fs::create_dir_all(plain.join(".git")).unwrap();
        assert!(measure(&locations, &plain, &[]).is_err());
        fs::remove_dir_all(clone.join(".git")).unwrap();
        std::os::unix::fs::symlink(plain.join(".git"), clone.join(".git")).unwrap();
        assert!(measure(&locations, &locations.clone_directory(&name), &[]).is_err());
    }

    #[test]
    fn a_confirmation_adds_to_the_last_and_clears_a_refusal() {
        let (_home, locations, name, _clone) = setup();
        assert_eq!(read(&locations, &name), None);
        confirm(&locations, &name, &[commit('b'), "HEAD".to_owned()]).unwrap();
        {
            let _held = lock::acquire(
                &lock::holds_lock(&locations, &name),
                LockPurpose::HoldsChange,
                Wait::Yes,
            )
            .unwrap();
            let found = LocalWork {
                commits: 2,
                tips: vec![commit('c')],
            };
            refuse_locked(&locations, &name, found.clone()).unwrap();
            assert_eq!(read(&locations, &name).unwrap().refused, Some(found));
        }
        confirm(&locations, &name, &[commit('a'), commit('b')]).unwrap();
        let record = read(&locations, &name).unwrap();
        assert_eq!(record.confirmed, [commit('a'), commit('b')]);
        assert_eq!(record.refused, None);
        assert_eq!(recorded(&locations).unwrap(), std::slice::from_ref(&name));
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(locations.removal_record(&name))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "owner-only");
        forget(&locations, &name).unwrap();
        assert_eq!(read(&locations, &name), None);
        assert!(recorded(&locations).unwrap().is_empty());
    }

    #[test]
    fn a_record_seeddesk_cannot_read_confirms_nothing_and_is_left_alone() {
        let (_home, locations, name, _clone) = setup();
        fs::create_dir_all(locations.removals()).unwrap();
        let newer = br#"{"schema": 2, "confirmed": []}"#;
        seeddesk_atomic_file::write(locations.removal_record(&name), newer).unwrap();
        assert_eq!(read(&locations, &name), None);
        let _held = lock::acquire(
            &lock::holds_lock(&locations, &name),
            LockPurpose::HoldsChange,
            Wait::Yes,
        )
        .unwrap();
        refuse_locked(&locations, &name, LocalWork::default()).unwrap();
        assert_eq!(fs::read(locations.removal_record(&name)).unwrap(), newer);
    }
}
