use super::*;
use crate::portal_dbus::contract_test_support::{
    assert_error_reply, assert_introspection, assert_owner_only_close, assert_portal_response,
    assert_properties_contract, close_call, PropertiesContract,
};
use std::collections::VecDeque;

const OWNER: &str = ":1.50";
const OTHER: &str = ":1.51";
const REQUEST: &str = "/org/freedesktop/portal/desktop/request/1_50/background";
const CALLER: BackgroundCaller = BackgroundCaller {
    pid: 51,
    start_ticks: 987,
};

#[derive(Default)]
struct ControlledTransport(Mutex<VecDeque<(Work, Sender<Answer>)>>);
impl Transport for Arc<ControlledTransport> {
    fn submit(&self, work: Work, answers: Sender<Answer>) {
        self.0.lock().unwrap().push_back((work, answers));
    }
}
impl ControlledTransport {
    fn take(&self) -> (Work, Sender<Answer>) {
        self.0.lock().unwrap().pop_front().unwrap()
    }
    fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }
    fn complete(&self, reply: Reply) -> WorkSummary {
        let (work, answers) = self.take();
        Self::answer(work, answers, reply)
    }
    fn complete_last(&self, reply: Reply) -> WorkSummary {
        let (work, answers) = self.0.lock().unwrap().pop_back().unwrap();
        Self::answer(work, answers, reply)
    }
    fn answer(work: Work, answers: Sender<Answer>, reply: Reply) -> WorkSummary {
        let summary = WorkSummary {
            operation: work.operation,
            issued_at_millis: work.issued_at_millis,
            caller: work.caller,
            cancelled: work.cancelled.load(Ordering::Acquire),
        };
        assert!(answers
            .send(Answer {
                id: work.id,
                reply: Ok(reply),
                cleanup: work.cleanup,
                permit: work.permit
            })
            .is_ok());
        summary
    }
}
struct WorkSummary {
    operation: Operation,
    issued_at_millis: Option<u64>,
    caller: Option<BackgroundCaller>,
    cancelled: bool,
}

fn fixture() -> (Background, Arc<ControlledTransport>) {
    let transport = Arc::new(ControlledTransport::default());
    (
        Background::with_transport(Box::new(transport.clone()), || Some(100)),
        transport,
    )
}
fn method(owner: &str, path: &str, interface: &str, member: &str, body: Vec<Value>) -> Message {
    crate::test_dbus::object_call(owner, 91, path, interface, member, body)
}
fn request(owner: &str, extra: Vec<(&str, Value)>) -> Message {
    let mut opts = if extra.iter().any(|(k, _)| *k == "handle_token") {
        Vec::new()
    } else {
        vec![("handle_token", Value::Str("background".into()))]
    };
    opts.extend(extra);
    method(
        owner,
        PORTAL_PATH,
        INTERFACE,
        "RequestBackground",
        vec![Value::Str(String::new()), dictionary(opts)],
    )
}
fn status(owner: &str, text: Option<&str>) -> Message {
    method(
        owner,
        PORTAL_PATH,
        INTERFACE,
        "SetStatus",
        vec![dictionary(
            text.map(|t| vec![("message", Value::Str(t.into()))])
                .unwrap_or_default(),
        )],
    )
}
fn close(owner: &str) -> Message {
    close_call(owner, REQUEST, REQUEST_INTERFACE)
}
fn handle(service: &mut Background, call: &Message, used: &mut BTreeSet<String>) -> Vec<Message> {
    service
        .handle(call, Some(CALLER), used, &BTreeSet::new())
        .unwrap()
}

#[test]
fn background_properties_validation_identity_and_clock_contracts() {
    let (mut service, transport) = fixture();
    let mut used = BTreeSet::new();
    let props = PropertiesContract {
        malformed_error: Some(INVALID_ARGUMENT),
        ..PropertiesContract::new(
            OWNER,
            PORTAL_PATH,
            INTERFACE,
            &[("version", Value::Uint32(2))],
        )
    };
    assert_properties_contract(
        |m| service.handle(m, Some(CALLER), &mut used, &BTreeSet::new()),
        &props,
    );
    assert_introspection(
        INTROSPECTION,
        &["name=\"RequestBackground\"", "name=\"SetStatus\""],
        &[],
        None,
    );
    assert!(service.wait_duration().is_none() && transport.len() == 0);

    // Syntax errors are invalid even without caller identity.
    let mut malformed = request(OWNER, vec![]);
    malformed.body.remove(0);
    for msg in [malformed, status(OWNER, Some("two\nlines"))] {
        assert_error_reply(
            &service
                .handle(&msg, None, &mut used, &BTreeSet::new())
                .unwrap(),
            INVALID_ARGUMENT,
        );
    }

    // SetStatus requires fresh authenticated birth on each call; unicode/line-break validation.
    for bad in [
        None,
        Some(BackgroundCaller {
            pid: 51,
            start_ticks: 0,
        }),
        Some(BackgroundCaller {
            pid: 0,
            start_ticks: 987,
        }),
    ] {
        assert_error_reply(
            &service
                .handle(
                    &status(OWNER, Some("Working")),
                    bad,
                    &mut used,
                    &BTreeSet::new(),
                )
                .unwrap(),
            NOT_ALLOWED,
        );
    }
    assert!(
        handle(&mut service, &status(OWNER, Some("Working")), &mut used).is_empty()
            && used.is_empty()
    );
    let work = transport.complete(Reply::StatusSet);
    assert_eq!(work.caller, Some(CALLER));
    assert!(
        matches!(work.operation, Operation::SetStatus { sender, message: Some(m) } if sender == OWNER && m == "Working")
    );
    assert!(service.poll()[0].body.is_empty());
    assert_error_reply(
        &service
            .handle(&status(OWNER, None), None, &mut used, &BTreeSet::new())
            .unwrap(),
        NOT_ALLOWED,
    );
    assert!(handle(&mut service, &status(OWNER, None), &mut used).is_empty());
    assert!(matches!(
        transport.complete(Reply::StatusSet).operation,
        Operation::SetStatus { message: None, .. }
    ));
    assert!(
        service.poll()[0].body.is_empty()
            && service.requests.is_empty()
            && service.wait_duration().is_none()
    );

    assert!(handle(
        &mut service,
        &status(OWNER, Some(&"🌱".repeat(96))),
        &mut used
    )
    .is_empty());
    transport.complete(Reply::StatusSet);
    service.poll();
    for bad_text in [
        "🌱".repeat(97),
        "line\nnext".into(),
        "line\rnext".into(),
        "line\u{2028}next".into(),
        "line\u{2029}next".into(),
        "nul\0".into(),
    ] {
        assert_error_reply(
            &handle(&mut service, &status(OWNER, Some(&bad_text)), &mut used),
            INVALID_ARGUMENT,
        );
    }

    for extra in [
        vec![("autostart", Value::Str("yes".into()))],
        vec![("dbus-activatable", Value::Uint32(1))],
        vec![("reason", Value::Str("r".repeat(257)))],
        vec![("reason", Value::Str("untrusted\nline".into()))],
        vec![("commandline", Value::strings(Vec::<String>::new()))],
        vec![("commandline", Value::strings(vec!["".into()]))],
        vec![("commandline", Value::strings(vec!["arg".into(); 33]))],
        vec![("commandline", Value::strings(vec!["x".repeat(1025)]))],
        vec![("commandline", Value::strings(vec!["x".repeat(1024); 9]))],
        vec![(
            "commandline",
            Value::strings(vec!["app".into(), "bad\0arg".into()]),
        )],
        vec![("handle_token", Value::Str("../other".into()))],
        vec![("ignored", Value::Str("x".repeat(MAX_OPTIONS_BYTES + 1)))],
        vec![(
            "ignored",
            Value::strings(vec![String::new(); MAX_OPTIONS_NODES]),
        )],
    ] {
        assert_error_reply(
            &handle(&mut service, &request(OWNER, extra), &mut used),
            INVALID_ARGUMENT,
        );
    }
    let dup = method(
        OWNER,
        PORTAL_PATH,
        INTERFACE,
        "SetStatus",
        vec![dictionary(vec![
            ("message", Value::Str("one".into())),
            ("message", Value::Str("two".into())),
        ])],
    );
    assert_error_reply(&handle(&mut service, &dup, &mut used), INVALID_ARGUMENT);
    assert!(used.is_empty() && transport.len() == 0);

    let (mut no_clock, no_clock_tx) = fixture();
    no_clock.now_millis = || None;
    assert_error_reply(
        &handle(&mut no_clock, &request(OWNER, vec![]), &mut used),
        NOT_ALLOWED,
    );
    assert!(
        used.is_empty()
            && no_clock.owners.is_empty()
            && no_clock.pending.is_empty()
            && no_clock_tx.len() == 0
            && no_clock.wait_duration().is_none()
    );
}

#[test]
fn background_request_responses_close_handles_and_call_age_contracts() {
    let (mut service, transport) = fixture();
    let mut used = BTreeSet::new();
    let reply = handle(
        &mut service,
        &request(OWNER, vec![("autostart", Value::Bool(true))]),
        &mut used,
    );
    assert_eq!(reply[0].body, vec![Value::ObjectPath(REQUEST.into())]);
    assert!(service.poll().is_empty() && service.wait_duration() == Some(PENDING_POLL));
    let work = transport.complete(Reply::Background {
        background: true,
        autostart: false,
    });
    assert_eq!(work.caller, Some(CALLER));
    assert!(
        matches!(work.operation, Operation::RequestBackground { sender, autostart: true, .. } if sender == OWNER)
    );
    let replies = service.poll();
    assert_eq!(replies.len(), 1);
    assert_portal_response(&replies[0], OWNER, REQUEST, 0);
    assert_eq!(
        replies[0].body[1].entry("background"),
        Some(&Value::Bool(true))
    );
    assert_eq!(
        replies[0].body[1].entry("autostart"),
        Some(&Value::Bool(false))
    );
    assert!(service.wait_duration().is_none() && used.contains(REQUEST));

    // Owner-only Close before/after worker answer suppresses late response and triggers Cancel cleanup.
    for answer_first in [false, true] {
        let (mut svc, tx) = fixture();
        let mut used = BTreeSet::new();
        handle(&mut svc, &request(OWNER, vec![]), &mut used);
        if answer_first {
            tx.complete(Reply::Background {
                background: true,
                autostart: true,
            });
            handle(&mut svc, &close(OWNER), &mut used);
        } else {
            assert_owner_only_close(
                |m| svc.handle(m, Some(CALLER), &mut used, &BTreeSet::new()),
                REQUEST,
                REQUEST_INTERFACE,
                OWNER,
                OTHER,
                NOT_ALLOWED,
            );
            assert!(
                tx.complete(Reply::Background {
                    background: true,
                    autostart: false
                })
                .cancelled
            );
        }
        assert!(svc.poll().is_empty());
        let cleanup = tx.complete(Reply::Cancelled);
        assert!(
            matches!(cleanup.operation, Operation::Cancel { sender, request_handle } if sender == OWNER && request_handle == REQUEST)
        );
        assert_eq!(cleanup.caller, None);
        assert!(svc.poll().is_empty() && svc.wait_duration().is_none());
        assert_error_reply(
            &handle(&mut svc, &request(OWNER, vec![]), &mut used),
            NOT_ALLOWED,
        );
    }

    // Shared used/external namespaces without lifetime quota.
    for (mut u, ext) in [
        (BTreeSet::from([REQUEST.into()]), BTreeSet::new()),
        (BTreeSet::new(), BTreeSet::from([REQUEST.into()])),
    ] {
        let (mut svc, tx) = fixture();
        assert_error_reply(
            &svc.handle(&request(OWNER, vec![]), Some(CALLER), &mut u, &ext)
                .unwrap(),
            NOT_ALLOWED,
        );
        assert_eq!(tx.len(), 0);
    }
    let (mut svc, tx) = fixture();
    let history: BTreeSet<_> = (0..2_048)
        .map(|i| handle_path(REQUEST_PREFIX, OWNER, &format!("old_{i}")))
        .collect();
    let mut used = history.clone();
    let call = request(OWNER, vec![]);
    let reply = handle(&mut svc, &call, &mut used);
    assert_eq!(
        (reply[0].error_name.as_ref(), &reply[0].body, tx.len()),
        (None, &vec![Value::ObjectPath(REQUEST.into())], 1)
    );
    tx.complete(Reply::Background {
        background: true,
        autostart: false,
    });
    let resp = svc.poll();
    assert_eq!((resp.len(), resp[0].path.as_deref()), (1, Some(REQUEST)));
    assert!(history.is_subset(&used) && used.len() == history.len() + 1);
    assert_error_reply(&handle(&mut svc, &call, &mut used), NOT_ALLOWED);
    assert_eq!(tx.len(), 0);

    for (outcome, code) in [
        (Reply::NotAllowed, 2),
        (Reply::Cancelled, 1),
        (Reply::Failed, 2),
    ] {
        let (mut svc, tx) = fixture();
        let mut used = BTreeSet::new();
        handle(&mut svc, &request(OWNER, vec![]), &mut used);
        tx.complete(outcome);
        let resp = svc.poll();
        assert_eq!(
            (&resp[0].body[0], &resp[0].body[1]),
            (&Value::Uint32(code), &empty_dictionary())
        );
    }

    // Call age captured at admission; cleanup carries no grant stamp.
    let (mut svc, tx) = fixture();
    let mut used = BTreeSet::new();
    handle(&mut svc, &request(OWNER, vec![]), &mut used);
    let (old_work, old_answers) = tx.take();
    assert_eq!(old_work.issued_at_millis, Some(100));
    svc.now_millis = || Some(400);
    handle(&mut svc, &status(OTHER, None), &mut used);
    assert_eq!(tx.complete(Reply::StatusSet).issued_at_millis, Some(400));
    assert_eq!(svc.poll().len(), 1);
    handle(&mut svc, &close(OWNER), &mut used);
    ControlledTransport::answer(old_work, old_answers, Reply::Cancelled);
    assert!(svc.poll().is_empty());
    let cleanup = tx.complete(Reply::Cancelled);
    assert_eq!((cleanup.issued_at_millis, cleanup.caller), (None, None));
    assert!(svc.poll().is_empty());
}

#[test]
fn background_owner_loss_bounds_and_cleanup_reserve_contracts() {
    // Owner loss retires exact sender & suppresses pending status reply.
    let (mut svc, tx) = fixture();
    let mut used = BTreeSet::new();
    for owner in [OWNER, OTHER] {
        handle(&mut svc, &status(owner, Some("Working")), &mut used);
        tx.complete(Reply::StatusSet);
        svc.poll();
    }
    svc.disconnected(Some(OWNER));
    let cleanup = tx.complete(Reply::Cancelled);
    assert!(
        matches!(cleanup.operation, Operation::OwnerLost { sender } if sender == OWNER)
            && cleanup.caller.is_none()
    );
    svc.poll();
    assert_eq!(
        (svc.owners.clone(), svc.wait_duration()),
        (BTreeSet::from([OTHER.into()]), None)
    );
    svc.disconnected(None);
    assert!(
        matches!(tx.complete(Reply::Cancelled).operation, Operation::OwnerLost { sender } if sender == OTHER)
    );
    assert!(svc.poll().is_empty());
    assert_error_reply(
        &handle(&mut svc, &status(OWNER, Some("late")), &mut used),
        NOT_ALLOWED,
    );

    let (mut svc, tx) = fixture();
    handle(&mut svc, &status(OWNER, Some("Working")), &mut used);
    svc.disconnected(Some(OWNER));
    assert!(tx.complete(Reply::StatusSet).cancelled && svc.poll().is_empty() && tx.len() == 2);
    for _ in 0..2 {
        assert!(
            matches!(tx.complete(Reply::Cancelled).operation, Operation::OwnerLost { sender } if sender == OWNER)
        );
    }
    assert!(svc.poll().is_empty() && svc.wait_duration().is_none());

    let (mut svc, tx) = fixture();
    for _ in 0..MAX_PENDING {
        assert!(handle(&mut svc, &status(OWNER, Some("Working")), &mut used).is_empty());
    }
    assert_error_reply(
        &handle(&mut svc, &status(OWNER, Some("Working")), &mut used),
        NOT_ALLOWED,
    );
    assert_eq!(tx.len(), MAX_PENDING);
    svc.disconnected(None);
    assert!(svc.workers.load(Ordering::Acquire) <= MAX_WORKERS);
    for _ in 0..MAX_PENDING {
        tx.complete(Reply::StatusSet);
    }
    assert!(svc.poll().is_empty());
    while tx.len() > 0 {
        tx.complete(Reply::Cancelled);
    }
    assert!(svc.poll().is_empty() && svc.wait_duration().is_none());

    let (mut svc, tx) = fixture();
    for n in 0..MAX_OWNERS {
        handle(
            &mut svc,
            &status(&format!(":1.{}", n + 100), None),
            &mut used,
        );
        tx.complete(Reply::StatusSet);
        svc.poll();
    }
    assert_error_reply(
        &handle(&mut svc, &status(OWNER, None), &mut used),
        NOT_ALLOWED,
    );
    assert!(svc.wait_duration().is_none());
    for _ in 0..MAX_PENDING {
        assert!(handle(&mut svc, &status(":1.100", None), &mut used).is_empty());
    }
    svc.disconnected(None);
    assert_eq!(
        (tx.len(), svc.workers.load(Ordering::Acquire)),
        (MAX_OWNERS + MAX_PENDING, MAX_WORKERS)
    );

    // Cleanup reserve survives repeated owner and admission cycles.
    let (mut svc, tx) = fixture();
    handle(&mut svc, &request(OWNER, vec![]), &mut used);
    let mut late = Some(tx.take());
    handle(&mut svc, &close(OWNER), &mut used);
    svc.disconnected(Some(OWNER));
    assert_eq!(tx.len(), 1);
    for cycle in 0..8 {
        let owners: Vec<_> = (0..MAX_OWNERS)
            .map(|n| format!(":1.{}", 100 + cycle * MAX_OWNERS + n))
            .collect();
        for owner in &owners {
            assert!(handle(&mut svc, &status(owner, None), &mut used).is_empty());
            tx.complete_last(Reply::StatusSet);
            assert_eq!(svc.poll().len(), 1);
        }
        let retained = svc.workers.load(Ordering::Acquire);
        assert!(retained > 0);
        for _ in retained..MAX_PENDING {
            assert!(handle(&mut svc, &status(&owners[0], None), &mut used).is_empty());
        }
        for _ in 0..2 {
            tx.complete_last(Reply::StatusSet);
        }
        assert_eq!(svc.workers.load(Ordering::Acquire), MAX_PENDING);
        for owner in &owners {
            svc.disconnected(Some(owner));
            assert!(svc.workers.load(Ordering::Acquire) + svc.owners.len() <= MAX_WORKERS);
        }
        assert_eq!(svc.workers.load(Ordering::Acquire), MAX_WORKERS);
        assert!(
            svc.owners.is_empty()
                && svc.poll().is_empty()
                && svc.workers.load(Ordering::Acquire) == MAX_WORKERS
        );
        if cycle == 3 {
            let (work, answers) = late.take().unwrap();
            assert!(work.cancelled.load(Ordering::Acquire));
            ControlledTransport::answer(
                work,
                answers,
                Reply::Background {
                    background: true,
                    autostart: true,
                },
            );
            assert!(svc.poll().is_empty() && svc.workers.load(Ordering::Acquire) == MAX_WORKERS);
        }
        assert_error_reply(
            &handle(&mut svc, &status(OTHER, None), &mut used),
            NOT_ALLOWED,
        );
        while tx.len() > 1 {
            tx.complete_last(Reply::StatusSet);
            assert!(svc.poll().is_empty());
        }
        assert_eq!(
            svc.workers.load(Ordering::Acquire),
            1 + usize::from(late.is_some())
        );
        assert!(svc.pending.is_empty());
    }
    assert!(late.is_none());
    assert!(
        matches!(tx.complete(Reply::Cancelled).operation, Operation::OwnerLost { sender } if sender == OWNER)
    );
    assert!(
        svc.poll().is_empty()
            && svc.workers.load(Ordering::Acquire) == 0
            && svc.wait_duration().is_none()
    );
}

#[path = "background_hub_tests.rs"]
mod hub;
