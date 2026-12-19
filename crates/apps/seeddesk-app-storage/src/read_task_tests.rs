use super::ReadTask;
use std::sync::{atomic::Ordering, mpsc};

#[test]
fn cancellation_retains_one_running_task_until_acknowledged() {
    let (started, began) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let task = ReadTask::start_cancellable_named("blending the models", move |stop| {
        started.send(()).unwrap();
        released.recv().unwrap();
        assert!(stop.load(Ordering::Relaxed));
        Ok(7)
    })
    .unwrap();
    began.recv().unwrap();
    task.cancel();
    assert_eq!(task.poll(), None);
    release.send(()).unwrap();
    assert_eq!(task.finish(), Ok(7));
}

#[test]
fn stopped_work_names_the_operation_and_legacy_errors_stay_compatible() {
    let (send, receive) = mpsc::channel::<Result<(), String>>();
    drop(send);
    let named = ReadTask {
        result: receive,
        cancellation: Default::default(),
        operation: Some("blending the models"),
    };
    let error = named.poll().unwrap().unwrap_err();
    assert!(error.contains("blending the models"));
    assert!(!error.contains("document reader"));
    let (send, receive) = mpsc::channel::<Result<(), String>>();
    drop(send);
    let legacy = ReadTask {
        result: receive,
        cancellation: Default::default(),
        operation: None,
    };
    assert_eq!(
        legacy.poll().unwrap().unwrap_err(),
        "The document reader stopped before finishing. This machine may not have enough memory."
    );
}
