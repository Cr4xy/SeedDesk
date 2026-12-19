use super::{spawn, Lane, Query};
use crate::git::{Head, Mark, Reading};
use crate::wait::{self, Interest};
use crate::worker::Event;
use std::ffi::OsString;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::Duration;

/// Only a lane that never answers at all takes this long.
const HANG_GUARD: Duration = Duration::from_secs(90);

fn git(directory: &Path, arguments: &[&str]) {
    let ran = Command::new(crate::git::GIT)
        .current_dir(directory)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .args(arguments)
        .output()
        .expect("git runs");
    assert!(
        ran.status.success(),
        "git {arguments:?}: {}",
        String::from_utf8_lossy(&ran.stderr)
    );
}

fn lane() -> (Arc<Lane>, Receiver<Event>) {
    let (events, answers) = std::sync::mpsc::channel();
    let events = std::sync::Mutex::new(events);
    let lane = spawn(Arc::new(move |event| {
        events.lock().unwrap().send(event).is_ok()
    }))
    .expect("a lane");
    (lane, answers)
}

fn answer(
    answers: &Receiver<Event>,
    wanted: impl Fn(Option<&Reading>) -> bool,
) -> (u64, Option<Box<Reading>>) {
    loop {
        match answers.recv_timeout(HANG_GUARD).expect("the lane answers") {
            Event::Git {
                request, reading, ..
            } if wanted(reading.as_deref()) => return (request, reading),
            Event::Git { .. } => {}
            event => panic!("the Git lane said {event:?}"),
        }
    }
}

fn mark(reading: Option<&Reading>, name: &str) -> Option<Mark> {
    let status = reading?.status.as_ref()?;
    Some(status.marks.get(&OsString::from(name))?.mark)
}

#[test]
fn work_done_in_a_terminal_is_answered_without_being_asked_again() {
    let scratch = crate::test_support::Directory::new("git-lane");
    let root = scratch.path.clone();
    git(&root, &["init", "-q", "-b", "main"]);
    seeddesk_atomic_file::write(root.join("notes.txt"), b"one\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "first"]);
    seeddesk_atomic_file::write(root.join("notes.txt"), b"two\n").unwrap();

    let (lane, answers) = lane();
    lane.ask(Query {
        request: 7,
        path: Some(root.clone()),
    });
    // The branch comes first, read from the disk, before Git has answered.
    let (request, first) = answer(&answers, |_| true);
    let first = first.expect("a repository");
    assert_eq!(request, 7);
    assert_eq!(first.head, Head::Branch("main".into()));
    assert_eq!(first.status, None);
    answer(&answers, |reading| {
        mark(reading, "notes.txt") == Some(Mark::Changed)
    });

    git(&root, &["add", "notes.txt"]);
    answer(&answers, |reading| {
        mark(reading, "notes.txt") == Some(Mark::Staged)
    });
    git(&root, &["commit", "-q", "-m", "second"]);
    answer(&answers, |reading| {
        reading.is_some_and(|reading| {
            reading
                .status
                .as_ref()
                .is_some_and(|status| status.marks.is_empty())
        })
    });
    git(&root, &["checkout", "-q", "-b", "topic"]);
    let (request, _) = answer(&answers, |reading| {
        reading.is_some_and(|reading| reading.head == Head::Branch("topic".into()))
    });
    assert_eq!(request, 7, "every answer is to the question standing");
    lane.close();
}

#[test]
fn a_folder_outside_any_repository_is_answered_with_nothing() {
    let (lane, answers) = lane();
    lane.ask(Query {
        request: 3,
        path: Some(PathBuf::from("/proc")),
    });
    assert_eq!(answer(&answers, |_| true), (3, None));
    lane.close();
}

fn readable(wake: &wait::Wake) -> bool {
    wait::ready(wake.as_fd(), Interest::Readable, &wait::Now).unwrap()
}

#[test]
fn asking_again_about_the_same_folder_lets_git_finish_and_another_folder_stops_it() {
    let lane = Lane::new().unwrap();
    let here = PathBuf::from("/here");
    let query = |path: &Path| Query {
        request: 1,
        path: Some(path.to_owned()),
    };
    assert!(lane.begin(&here));
    // A file rewritten every second must not keep Git from ever answering.
    lane.ask(query(&here));
    assert!(!readable(&lane.stop));
    lane.ask(query(Path::new("/there")));
    assert!(readable(&lane.stop));
    lane.end();
    assert_eq!(lane.take(), Ok(Some(query(Path::new("/there")))));
    // A question that came before Git was started is answered instead.
    lane.ask(query(Path::new("/third")));
    assert!(!lane.begin(Path::new("/there")));
    lane.close();
    assert_eq!(lane.take(), Err(()));
}
