//! The facts the Mutator and the Merge Manager hand the private-terms check,
//! read from a home of the test's own (`private_terms.rs`).

use super::{gather, write, Facts, ListState, Sources, FILE, LIST_FILE};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::fs;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{ExitStatus, Output};

/// The format both sides read (`tests/vm/test_private_terms_check.py`).
const FIXTURE: &str = include_str!("../private_terms_fixture.json");

fn answer(code: i32, stdout: &str, stderr: &str) -> io::Result<Output> {
    Ok(Output {
        status: ExitStatus::from_raw(code << 8),
        stdout: stdout.as_bytes().to_vec(),
        stderr: stderr.as_bytes().to_vec(),
    })
}

/// Git and SSH as the fixture's computer answers them.
fn programs(program: &str, arguments: &[&str]) -> io::Result<Output> {
    match (program, arguments) {
        ("git", ["config", "--global", "--get-all", "user.email"]) => {
            answer(0, "someone@example.invalid\n", "")
        }
        ("ssh", ["-G", "--", "buildhost"]) => {
            answer(0, "user builder\nhostname 192.0.2.10\nport 22\n", "")
        }
        _ => answer(2, "", "not asked for"),
    }
}

fn write_json(path: &Path, value: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}

fn configured_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    write_json(
        &root.join(".config/seeddesk/app-repositories.json"),
        &json!({"schema": 1, "repositories": [{
            "name": "team-apps", "url": "https://git.example.invalid/team/team-apps.git",
            "trust": "co_dev"}]}),
    );
    let clone = root.join(".local/share/seeddesk/app-repositories/team-apps");
    for app in ["notes-vault", "weather"] {
        fs::create_dir_all(clone.join(app)).unwrap();
        seeddesk_atomic_file::write(clone.join(app).join("seeddesk-app.toml"), "").unwrap();
    }
    // A directory without an app manifest is no app.
    fs::create_dir_all(clone.join("docs")).unwrap();
    write_json(
        &root.join(".config/seeddesk/gate-runner-servers.json"),
        &json!({"schema": 1, "servers": [{"alias": "buildhost", "enabled": true}]}),
    );
    write_json(&root.join(".config").join(LIST_FILE), &fixture["hand_list"]);
    home
}

fn gather_in(home: &Path, run: &dyn Fn(&str, &[&str]) -> io::Result<Output>) -> Facts {
    gather(&Sources {
        account: Some("someone".to_owned()),
        account_home: Some("/home/someone".to_owned()),
        home: home.to_owned(),
        config: home.join(".config"),
        host: Some("workbench7".to_owned()),
        run,
    })
}

#[test]
fn the_facts_of_a_configured_home_are_the_fixture_both_sides_read() {
    let home = configured_home();
    let facts = gather_in(home.path(), &programs);
    assert_eq!(facts.list, ListState::Read);
    // The list is named where it was read; the fixture names the account's
    // usual place, which the test's own home is not.
    let mut written = serde_json::to_value(&facts).unwrap();
    assert_eq!(
        written["list_path"],
        json!(home.path().join(".config").join(LIST_FILE))
    );
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    written["list_path"] = fixture["list_path"].clone();
    // The home the facts name is the account's, never the directory the
    // configuration was read from.
    assert_eq!(written, fixture);
}

#[test]
fn without_the_owners_list_the_check_is_off_and_nothing_else_is_read() {
    let home = configured_home();
    fs::remove_file(home.path().join(".config").join(LIST_FILE)).unwrap();
    let asked = RefCell::new(Vec::new());
    let recording = |program: &str, arguments: &[&str]| {
        asked.borrow_mut().push(program.to_owned());
        programs(program, arguments)
    };
    let facts = gather_in(home.path(), &recording);
    assert_eq!(facts.list, ListState::Absent);
    assert!(asked.borrow().is_empty(), "ran {:?}", asked.borrow());
    assert!(facts.problems.is_empty(), "{:?}", facts.problems);
    assert_eq!(facts.account, None);
    assert_eq!(facts.home, None);
    assert_eq!(facts.host, None);
    assert!(facts.emails.is_empty());
    assert!(facts.repositories.is_empty());
    assert!(facts.servers.is_empty());
    assert_eq!(facts.hand_list, None);
    let written = serde_json::to_value(&facts).unwrap();
    assert_eq!(written["list"], json!("absent"));
}

#[test]
fn a_list_holding_null_is_read_never_absent() {
    let home = tempfile::tempdir().unwrap();
    write_json(&home.path().join(".config").join(LIST_FILE), &Value::Null);
    let none = |_: &str, _: &[&str]| answer(1, "", "");
    let facts = gather_in(home.path(), &none);
    assert_eq!(facts.list, ListState::Read);
    // Handed on as it stands: the check refuses it as no list of the schema.
    assert_eq!(facts.hand_list, Some(Value::Null));
    assert_eq!(facts.account.as_deref(), Some("someone"));
}

#[test]
fn what_cannot_be_read_is_handed_on_as_a_problem_never_left_out_silently() {
    let home = configured_home();
    seeddesk_atomic_file::write(home.path().join(".config").join(LIST_FILE), "{ not json").unwrap();
    let failing = |program: &str, arguments: &[&str]| match program {
        "ssh" => answer(255, "", "Bad configuration option"),
        _ => programs(program, arguments),
    };
    let facts = gather_in(home.path(), &failing);
    assert_eq!(facts.list, ListState::Unusable, "never absent");
    assert_eq!(facts.hand_list, None);
    assert_eq!(facts.problems.len(), 2, "{:?}", facts.problems);
    assert!(facts.problems[0].starts_with("the owner's list ("));
    assert!(facts.problems[0].contains("is no JSON"));
    assert!(facts.problems[1].starts_with("ssh -G buildhost failed"));
    assert!(facts.problems[1].ends_with("Bad configuration option"));
    assert_eq!(
        facts.servers[0].host_name, None,
        "the alias itself is still handed"
    );
}

#[test]
fn the_facts_are_written_whole_where_the_sandbox_mounts_them() {
    let home = configured_home();
    let facts = gather_in(home.path(), &programs);
    let directory = home.path().join("state/private-terms/chat");
    let file = write(&directory, &facts).unwrap();
    assert_eq!(file, directory.join(FILE));
    let read: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(read, serde_json::to_value(&facts).unwrap());
}
