use super::*;
use std::sync::mpsc::{channel, Receiver, Sender};

fn held(entered: &Sender<usize>, label: usize) -> (Job, Sender<()>) {
    let (release, wait) = channel::<()>();
    let entered = entered.clone();
    let job: Job = Box::new(move |started| {
        assert!(started);
        entered.send(label).unwrap();
        let _ = wait.recv();
    });
    (job, release)
}

fn answered(send: &Sender<(usize, bool)>, label: usize) -> Job {
    let send = send.clone();
    Box::new(move |started| {
        send.send((label, started)).unwrap();
    })
}

fn wait_for(entered: &Receiver<usize>, count: usize) -> Vec<usize> {
    let mut labels = (0..count)
        .map(|_| entered.recv().unwrap())
        .collect::<Vec<_>>();
    labels.sort_unstable();
    labels
}

#[test]
fn a_check_somebody_asked_for_never_waits_behind_stuck_ones() {
    let executor = Arc::new(Executor::default());
    let (entered, started) = channel();
    let mut releases = Vec::new();
    for label in 0..REUSABLE {
        let (job, release) = held(&entered, label);
        executor.submit(Kind::Foreground, job);
        releases.push(release);
    }
    assert_eq!(
        wait_for(&started, REUSABLE),
        (0..REUSABLE).collect::<Vec<_>>()
    );
    // Every reusable worker is held by a call that has not returned. The
    // newest explicit check gets a worker of its own and answers at once.
    let (send, answers) = channel();
    executor.submit(Kind::Foreground, answered(&send, 9));
    assert_eq!(answers.recv().unwrap(), (9, true));
    let accounting = executor.accounting();
    assert_eq!(accounting.reusable, REUSABLE);
    assert_eq!(accounting.running, REUSABLE, "a stuck call stays counted");
    for release in releases {
        release.send(()).unwrap();
    }
    executor.close();
}

#[test]
fn work_nobody_waits_on_queues_for_a_reusable_worker_instead_of_overflowing() {
    let executor = Arc::new(Executor::default());
    let (entered, started) = channel();
    let mut releases = Vec::new();
    for label in 0..REUSABLE {
        let (job, release) = held(&entered, label);
        executor.submit(Kind::Foreground, job);
        releases.push(release);
    }
    wait_for(&started, REUSABLE);
    let (send, answers) = channel();
    executor.submit(Kind::Background, answered(&send, 7));
    let accounting = executor.accounting();
    assert_eq!((accounting.queued, accounting.overflow), (1, 0));
    assert!(answers.try_recv().is_err(), "it waits");
    releases.remove(0).send(()).unwrap();
    assert_eq!(answers.recv().unwrap(), (7, true));
    for release in releases {
        release.send(()).unwrap();
    }
    executor.close();
}

#[test]
fn closing_answers_what_still_waits_and_waits_for_nothing() {
    let executor = Arc::new(Executor::default());
    let (entered, started) = channel();
    let mut releases = Vec::new();
    for label in 0..REUSABLE {
        let (job, release) = held(&entered, label);
        executor.submit(Kind::Foreground, job);
        releases.push(release);
    }
    wait_for(&started, REUSABLE);
    let (send, answers) = channel();
    executor.submit(Kind::Background, answered(&send, 1));
    executor.close();
    assert_eq!(
        answers.recv().unwrap(),
        (1, false),
        "never started, and told so"
    );
    executor.submit(Kind::Foreground, answered(&send, 2));
    assert_eq!(answers.recv().unwrap(), (2, false));
    for release in releases {
        release.send(()).unwrap();
    }
}
