use std::sync::mpsc;

use super::super::ProxyDraft;
use super::*;
use crate::test_support::Directory;

fn complete(worker: &mut ProxyWorker, request: ProxyRequest) -> ProxyEvent {
    let token = worker
        .submit_with(request, |lane, job| {
            lane.work
                .start_foreground(|| {
                    let (sent, received) = mpsc::channel();
                    sent.send(job()).unwrap();
                    received
                })
                .is_ok()
        })
        .unwrap();
    let event = worker.poll().unwrap();
    assert_eq!(event.token, token);
    assert_eq!(event.request, request);
    assert!(!worker.is_busy());
    event
}

#[test]
fn owned_worker_load_edit_save_failure_reload_and_cancel_are_complete_without_a_bus() {
    let dir = Directory::new("proxy-worker");
    let store = Store::at(dir.join("proxy.json"));
    let mut worker = ProxyWorker::with_store(store.clone());
    assert!(worker.model().is_none());
    assert_eq!(
        worker.set_mode(ProxyMode::Direct),
        Err(ProxyWorkerError::NotLoaded)
    );
    assert!(!store.path().exists());
    assert_eq!(
        complete(&mut worker, ProxyRequest::Load).result,
        Ok(ProxyOutcome::Loaded)
    );
    worker.set_mode(ProxyMode::Manual).unwrap();
    worker
        .edit(ProxyField::Http, "invalid user input".into())
        .unwrap();
    let input = worker.model().unwrap().draft.clone();
    assert_eq!(
        complete(&mut worker, ProxyRequest::Save).result,
        Err(ProxyWorkerError::Preference(ProxyError::Endpoint))
    );
    assert_eq!(worker.model().unwrap().draft, input);
    assert!(!store.path().exists());
    worker
        .edit(ProxyField::Http, "http://proxy.test:8080".into())
        .unwrap();
    assert!(worker.can_save());
    assert_eq!(
        complete(&mut worker, ProxyRequest::Save).result,
        Ok(ProxyOutcome::Saved(SaveOutcome::Saved))
    );
    assert!(!worker.can_save());
    worker.set_mode(ProxyMode::Direct).unwrap();
    worker.cancel().unwrap();
    assert_eq!(worker.model().unwrap().draft.mode, ProxyMode::Manual);
    worker.set_mode(ProxyMode::Direct).unwrap();
    dir.write("proxy.json", "unreadable");
    let input = worker.model().unwrap().draft.clone();
    assert_eq!(
        complete(&mut worker, ProxyRequest::Reload).result,
        Err(ProxyWorkerError::Preference(ProxyError::Unreadable))
    );
    assert_eq!(worker.model().unwrap().draft, input);
    assert!(!worker.can_save());
    dir.write("proxy.json", r#"{"schema":1,"mode":"environment"}"#);
    assert_eq!(
        complete(&mut worker, ProxyRequest::Reload).result,
        Ok(ProxyOutcome::Reloaded)
    );
    assert_eq!(worker.model().unwrap().draft, ProxyDraft::default());
}

#[test]
fn pending_work_refuses_edits_and_late_invalidated_reads_cannot_replace_the_model() {
    let dir = Directory::new("proxy-worker-late");
    let mut worker = ProxyWorker::with_store(Store::at(dir.join("proxy.json")));
    complete(&mut worker, ProxyRequest::Load);
    worker.set_mode(ProxyMode::Direct).unwrap();
    let mut finish = None;
    worker
        .submit_with(ProxyRequest::Reload, |lane, job| {
            lane.work
                .start_foreground(|| {
                    let (sent, received) = mpsc::channel();
                    finish = Some((sent, job));
                    received
                })
                .is_ok()
        })
        .unwrap();
    assert!(worker.poll().is_none());
    assert_eq!(
        worker.set_mode(ProxyMode::Manual),
        Err(ProxyWorkerError::Busy)
    );
    assert_eq!(
        worker.edit(ProxyField::Http, "text".into()),
        Err(ProxyWorkerError::Busy)
    );
    assert_eq!(worker.cancel(), Err(ProxyWorkerError::Busy));
    assert!(matches!(
        worker.submit(ProxyRequest::Save),
        Err(ProxyWorkerError::Busy)
    ));
    worker.discard_read().unwrap();
    let (sent, job) = finish.unwrap();
    sent.send(job()).unwrap();
    assert_eq!(
        worker.poll().unwrap().result,
        Err(ProxyWorkerError::StaleReply)
    );
    assert_eq!(worker.model().unwrap().draft.mode, ProxyMode::Direct);
    assert!(!worker.is_busy());
    assert_eq!(
        complete(&mut worker, ProxyRequest::Save).result,
        Ok(ProxyOutcome::Saved(SaveOutcome::Saved))
    );
}

#[test]
fn a_started_save_is_owned_and_a_disconnected_worker_refuses_terminally() {
    let dir = Directory::new("proxy-worker-stop");
    let mut worker = ProxyWorker::with_store(Store::at(dir.join("proxy.json")));
    complete(&mut worker, ProxyRequest::Load);
    worker.set_mode(ProxyMode::Direct).unwrap();
    let before = worker.model().unwrap().draft.clone();
    worker
        .submit_with(ProxyRequest::Save, |lane, job| {
            drop(job); // The shared lane treats spawn refusal/panic as disconnect.
            lane.work
                .start_foreground(|| {
                    let (sent, received) = mpsc::channel();
                    drop(sent);
                    received
                })
                .is_ok()
        })
        .unwrap();
    assert_eq!(worker.discard_read(), Err(ProxyWorkerError::Busy));
    assert_eq!(
        worker.poll().unwrap().result,
        Err(ProxyWorkerError::Unavailable)
    );
    assert_eq!(worker.model().unwrap().draft, before);
    assert!(!worker.is_busy());
    assert_eq!(
        complete(&mut worker, ProxyRequest::Save).result,
        Ok(ProxyOutcome::Saved(SaveOutcome::Saved))
    );
}

#[test]
fn owner_identity_prevents_foreign_and_old_tokens_from_being_accepted() {
    let dir = Directory::new("proxy-worker-token");
    let store = Store::at(dir.join("proxy.json"));
    let mut first = ProxyWorker::with_store(store.clone());
    let mut second = ProxyWorker::with_store(store);
    let old = complete(&mut first, ProxyRequest::Load).token;
    let foreign = complete(&mut second, ProxyRequest::Load).token;
    assert_ne!(old, foreign);
    first
        .submit_with(ProxyRequest::Reload, |lane, job| {
            lane.work
                .start_foreground(|| {
                    let (sent, received) = mpsc::channel();
                    let mut reply = job();
                    reply.token = foreign;
                    sent.send(reply).unwrap();
                    received
                })
                .is_ok()
        })
        .unwrap();
    assert_eq!(
        first.poll().unwrap().result,
        Err(ProxyWorkerError::StaleReply)
    );
    let next = complete(&mut first, ProxyRequest::Reload).token;
    assert_ne!(old, next);
}

#[test]
fn production_worker_wakes_after_terminal_result_and_all_io_happens_off_the_window_thread() {
    let dir = Directory::new("proxy-worker-async");
    let handles = RunWorkers::default();
    let mut worker =
        ProxyWorker::with_store_and_workers(Store::at(dir.join("proxy.json")), handles.clone());
    let (sent, received) = mpsc::channel();
    worker.wake_with(Arc::new(move || {
        sent.send(std::thread::current().id()).unwrap();
    }));
    let token = worker.submit(ProxyRequest::Load).unwrap();
    assert_ne!(received.recv().unwrap(), std::thread::current().id());
    let event = worker.poll().unwrap();
    assert_eq!(event.token, token);
    assert_eq!(event.result, Ok(ProxyOutcome::Loaded));
    assert_eq!(handles.retained_for_test(), 1);
    worker.finish();
    assert_eq!(handles.retained_for_test(), 0);
}

#[test]
fn shutdown_joins_owned_local_work_and_never_cancels_an_admitted_save() {
    let dir = Directory::new("proxy-worker-join");
    let store = Store::at(dir.join("proxy.json"));
    let mut worker = ProxyWorker::with_store(store.clone());
    complete(&mut worker, ProxyRequest::Load);
    worker.set_mode(ProxyMode::Direct).unwrap();
    let (release, wait) = mpsc::channel();
    let threads = worker.workers.clone();
    worker
        .submit_with(ProxyRequest::Save, |lane, job| {
            lane.start_owned(false, &threads, move || {
                wait.recv().unwrap();
                job()
            })
        })
        .unwrap();
    assert!(worker.is_busy());
    assert_eq!(threads.retained_for_test(), 1);
    release.send(()).unwrap();
    worker.finish();
    assert_eq!(threads.retained_for_test(), 0);
    assert_eq!(
        store.load().unwrap().preference(),
        super::super::Preference::Direct
    );
}

#[test]
fn shared_run_owner_retains_a_save_after_its_page_is_dropped() {
    let dir = Directory::new("proxy-worker-shared-run");
    let store = Store::at(dir.join("proxy.json"));
    let workers = RunWorkers::default();
    let mut worker = ProxyWorker::with_store_and_workers(store.clone(), workers.clone());
    complete(&mut worker, ProxyRequest::Load);
    worker.set_mode(ProxyMode::Direct).unwrap();
    let (release, wait) = mpsc::channel();
    worker
        .submit_with(ProxyRequest::Save, |lane, job| {
            lane.start_owned(false, &workers, move || {
                wait.recv().unwrap();
                job()
            })
        })
        .unwrap();
    drop(worker); // Must not join the worker waiting on release below.
    assert_eq!(workers.retained_for_test(), 1);
    release.send(()).unwrap();
    workers.finish(); // The shell run owner joins after all window state drops.
    assert_eq!(
        store.load().unwrap().preference(),
        super::super::Preference::Direct
    );
}
