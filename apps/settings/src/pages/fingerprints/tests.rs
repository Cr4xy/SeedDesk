use super::{
    controller::{Controller, Job, SharedProgress},
    model::*,
    provider::{self, Bus},
};
use seeddesk_app_services::dbus::{Message, Value, MESSAGE_TYPE_SIGNAL};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
const OWNER: &str = ":1.42";
const LOGIN_OWNER: &str = ":1.7";
const PATH: &str = "/net/reactivated/Fprint/Device/0";
const SESSION_PATH: &str = "/org/freedesktop/login1/session/c2";
const DEVICE: &str = "net.reactivated.Fprint.Device";

fn target(revision: u64) -> Target {
    Target {
        uid: 1000,
        owner: OWNER.into(),
        path: PATH.into(),
        revision,
    }
}
fn snapshot(revision: u64) -> Snapshot {
    Snapshot {
        target: target(revision),
        reader: Reader {
            name: "Fixture reader".into(),
            scan_type: ScanType::Press,
            stages: None,
        },
        enrolled: vec![Finger::LeftThumb],
    }
}
#[derive(Clone, Copy, Default)]
enum Behavior {
    #[default]
    Normal,
    Cancel,
    CancelClaim,
    Lock,
    LockOnRelease,
    Unsupported,
    OwnerLoss,
    Denied,
    Disconnected,
    Malformed,
    NoReader,
    Missing,
    DeleteRefused,
}
struct Facts {
    owner: String,
    path: String,
    uid: u32,
    locked: bool,
    enrolled: Vec<Finger>,
    readers: Vec<String>,
    calls: Vec<Message>,
    closed: usize,
    behavior: Behavior,
}
impl Default for Facts {
    fn default() -> Self {
        Self {
            owner: OWNER.into(),
            path: PATH.into(),
            uid: 1000,
            locked: false,
            enrolled: vec![Finger::LeftThumb],
            readers: vec![PATH.into()],
            calls: Vec::new(),
            closed: 0,
            behavior: Behavior::Normal,
        }
    }
}
enum Incoming {
    Message(Message),
    Cancel,
}
struct FakeBus {
    facts: Arc<Mutex<Facts>>,
    incoming: VecDeque<Incoming>,
    serial: u32,
    cancelled: Arc<AtomicBool>,
}
fn signal(sender: &str, path: &str, interface: &str, member: &str, body: Vec<Value>) -> Message {
    let mut message = Message::call(sender, path, interface, member, body);
    message.kind = MESSAGE_TYPE_SIGNAL;
    message.sender = Some(sender.into());
    message.destination = None;
    message
}
fn enroll_status(sender: &str, path: &str, status: &str, done: bool) -> Message {
    signal(
        sender,
        path,
        DEVICE,
        "EnrollStatus",
        vec![Value::Str(status.into()), Value::Bool(done)],
    )
}
impl Bus for FakeBus {
    fn uid(&mut self) -> Result<u32, Failure> {
        Ok(self.facts.lock().unwrap().uid)
    }
    fn send(&mut self, mut call: Message) -> Result<u32, Failure> {
        self.serial += 1;
        call.serial = self.serial;
        let mut facts = self.facts.lock().unwrap();
        facts.calls.push(call.clone());
        let mut reply = Message::reply_to(&call);
        reply.sender = call.destination.clone();
        let method = call.member.as_deref().unwrap();
        let mut error = None;
        reply.body = match method {
            "GetNameOwner" => {
                let name = call.body[0].as_str().unwrap();
                if name == "org.freedesktop.login1" {
                    vec![Value::Str(LOGIN_OWNER.into())]
                } else if matches!(facts.behavior, Behavior::Missing) {
                    error = Some("org.freedesktop.DBus.Error.NameHasNoOwner");
                    vec![]
                } else {
                    vec![Value::Str(facts.owner.clone())]
                }
            }
            "StartServiceByName" => {
                error = Some("org.freedesktop.DBus.Error.ServiceUnknown");
                vec![]
            }
            "AddMatch" => vec![],
            "GetSessionByPID" => vec![Value::ObjectPath(SESSION_PATH.into())],
            "GetDefaultDevice" => {
                if matches!(facts.behavior, Behavior::Unsupported) {
                    error = Some("org.freedesktop.DBus.Error.UnknownMethod");
                    vec![]
                } else if matches!(facts.behavior, Behavior::NoReader) {
                    error = Some("net.reactivated.Fprint.Error.NoSuchDevice");
                    vec![]
                } else {
                    vec![Value::ObjectPath(facts.path.clone())]
                }
            }
            "GetDevices" => vec![Value::Array {
                element: "o".into(),
                items: facts
                    .readers
                    .iter()
                    .map(|path| Value::ObjectPath(path.clone()))
                    .collect(),
            }],
            "Get" => {
                let property = call.body[1].as_str().unwrap();
                let value = match property {
                    "User" => Value::Struct(vec![
                        Value::U32(1000),
                        Value::ObjectPath("/org/freedesktop/login1/user/_1000".into()),
                    ]),
                    "Active" => Value::Bool(true),
                    "LockedHint" => Value::Bool(facts.locked),
                    "name" => Value::Str("Fixture reader".into()),
                    "scan-type" => Value::Str("press".into()),
                    "num-enroll-stages" => Value::I32(2),
                    _ => panic!("unexpected property {property}"),
                };
                vec![Value::Variant(Box::new(value))]
            }
            "ListEnrolledFingers" => vec![Value::Array {
                element: "s".into(),
                items: facts
                    .enrolled
                    .iter()
                    .map(|finger| Value::Str(finger.as_str().into()))
                    .collect(),
            }],
            "Claim" => {
                if matches!(facts.behavior, Behavior::CancelClaim) {
                    self.incoming.push_back(Incoming::Cancel);
                }
                if matches!(facts.behavior, Behavior::Denied) {
                    error = Some("net.reactivated.Fprint.Error.PermissionDenied");
                }
                vec![]
            }
            "EnrollStart" => {
                // Unrelated owner/path signals, including a terminal failure,
                // must never finish or advance this retained reader's task.
                self.incoming.push_back(Incoming::Message(enroll_status(
                    ":1.99",
                    PATH,
                    "enroll-failed",
                    true,
                )));
                self.incoming.push_back(Incoming::Message(enroll_status(
                    OWNER,
                    "/other/device",
                    "enroll-stage-passed",
                    false,
                )));
                match facts.behavior {
                    Behavior::Cancel => self.incoming.push_back(Incoming::Cancel),
                    Behavior::Lock => {
                        facts.locked = true;
                        self.incoming.push_back(Incoming::Message(signal(
                            LOGIN_OWNER,
                            SESSION_PATH,
                            "org.freedesktop.login1.Session",
                            "Lock",
                            vec![],
                        )));
                    }
                    Behavior::OwnerLoss => {
                        facts.owner = ":1.43".into();
                        self.incoming.push_back(Incoming::Message(signal(
                            "org.freedesktop.DBus",
                            "/org/freedesktop/DBus",
                            "org.freedesktop.DBus",
                            "NameOwnerChanged",
                            vec![
                                Value::Str("net.reactivated.Fprint".into()),
                                Value::Str(OWNER.into()),
                                Value::Str(":1.43".into()),
                            ],
                        )));
                    }
                    Behavior::Disconnected => self.incoming.push_back(Incoming::Message(
                        enroll_status(OWNER, PATH, "enroll-disconnected", true),
                    )),
                    Behavior::Malformed => self.incoming.push_back(Incoming::Message(
                        enroll_status(OWNER, PATH, "enroll-completed", false),
                    )),
                    _ => {
                        facts
                            .enrolled
                            .push(Finger::parse(call.body[0].as_str().unwrap()).unwrap());
                        self.incoming.push_back(Incoming::Message(enroll_status(
                            OWNER,
                            PATH,
                            "enroll-stage-passed",
                            false,
                        )));
                        self.incoming.push_back(Incoming::Message(enroll_status(
                            OWNER,
                            PATH,
                            "enroll-completed",
                            true,
                        )));
                    }
                }
                vec![]
            }
            "DeleteEnrolledFinger" => {
                if matches!(facts.behavior, Behavior::DeleteRefused) {
                    error = Some("net.reactivated.Fprint.Error.PrintsNotDeleted");
                } else {
                    let finger = Finger::parse(call.body[0].as_str().unwrap()).unwrap();
                    facts.enrolled.retain(|present| *present != finger);
                }
                vec![]
            }
            "EnrollStop" | "Release" => {
                if method == "Release" && matches!(facts.behavior, Behavior::LockOnRelease) {
                    self.incoming.push_back(Incoming::Message(signal(
                        LOGIN_OWNER,
                        SESSION_PATH,
                        "org.freedesktop.login1.Session",
                        "Lock",
                        vec![],
                    )));
                }
                vec![]
            }
            _ => panic!("unexpected method {method}"),
        };
        if let Some(name) = error {
            reply = Message::error_to(&call, name, "injected refusal");
            reply.sender = call.destination.clone();
        }
        self.incoming.push_back(Incoming::Message(reply));
        Ok(self.serial)
    }
    fn receive(&mut self, _: Duration) -> Result<Option<Message>, Failure> {
        match self
            .incoming
            .pop_front()
            .expect("a deterministic fixture always provides the next reply")
        {
            Incoming::Message(message) => Ok(Some(message)),
            Incoming::Cancel => {
                self.cancelled.store(true, Ordering::Release);
                Ok(None)
            }
        }
    }
}
impl Drop for FakeBus {
    fn drop(&mut self) {
        self.facts.lock().unwrap().closed += 1;
    }
}
fn run_fixture(
    facts: Arc<Mutex<Facts>>,
    operation: Operation,
    cancelled: Arc<AtomicBool>,
) -> (Result<Snapshot, Failure>, Option<Progress>) {
    let progress = Arc::new(Mutex::new(None));
    let result = provider::run_with(
        FakeBus {
            facts,
            incoming: VecDeque::new(),
            serial: 0,
            cancelled: Arc::clone(&cancelled),
        },
        operation,
        cancelled,
        Arc::clone(&progress),
    );
    let progress = progress.lock().unwrap().take();
    (result, progress)
}
fn device_calls(facts: &Facts) -> Vec<&str> {
    facts
        .calls
        .iter()
        .filter(|call| call.interface.as_deref() == Some(DEVICE))
        .map(|call| call.member.as_deref().unwrap())
        .collect()
}

#[test]
fn refresh_lists_only_the_current_account_default_reader_without_claiming_or_mutating() {
    let facts = Arc::new(Mutex::new(Facts::default()));
    let (read, progress) = run_fixture(
        Arc::clone(&facts),
        Operation::Refresh { revision: 7 },
        Arc::new(AtomicBool::new(false)),
    );
    let read = read.unwrap();
    assert_eq!(read.target, target(7));
    assert_eq!(read.enrolled, [Finger::LeftThumb]);
    assert!(progress.is_none());
    let facts = facts.lock().unwrap();
    assert_eq!(device_calls(&facts), ["ListEnrolledFingers"]);
    assert_eq!(facts.closed, 1);
    let list = facts
        .calls
        .iter()
        .find(|call| call.member.as_deref() == Some("ListEnrolledFingers"))
        .unwrap();
    assert_eq!(list.destination.as_deref(), Some(OWNER));
    assert_eq!(list.path.as_deref(), Some(PATH));
    assert_eq!(list.body, [Value::Str(String::new())]);
    assert!(!facts
        .calls
        .iter()
        .any(|call| call.member.as_deref() == Some("GetDevices")));
}
#[test]
fn enrollment_pins_owner_reader_and_finger_and_stops_before_listing_and_releasing() {
    let facts = Arc::new(Mutex::new(Facts::default()));
    let (read, progress) = run_fixture(
        Arc::clone(&facts),
        Operation::Enroll {
            target: target(1),
            finger: Finger::RightIndex,
            revision: 2,
        },
        Arc::new(AtomicBool::new(false)),
    );
    assert_eq!(
        read.unwrap().enrolled,
        [Finger::LeftThumb, Finger::RightIndex]
    );
    assert_eq!(
        progress,
        Some(Progress {
            status: EnrollStatus::Completed,
            stages_passed: 1,
            stages_total: Some(2)
        })
    );
    let facts = facts.lock().unwrap();
    assert_eq!(
        device_calls(&facts),
        [
            "ListEnrolledFingers",
            "Claim",
            "EnrollStart",
            "EnrollStop",
            "ListEnrolledFingers",
            "Release"
        ]
    );
    // fprintd is asked once for its readers, before the reader is claimed.
    let position = |member: &str| {
        facts
            .calls
            .iter()
            .position(|call| call.member.as_deref() == Some(member))
            .unwrap()
    };
    let devices: Vec<&Message> = facts
        .calls
        .iter()
        .filter(|call| call.member.as_deref() == Some("GetDevices"))
        .collect();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].destination.as_deref(), Some(OWNER));
    assert!(position("GetDevices") < position("Claim"));
    for call in facts
        .calls
        .iter()
        .filter(|call| call.interface.as_deref() == Some(DEVICE))
    {
        assert_eq!(call.destination.as_deref(), Some(OWNER));
        assert_eq!(call.path.as_deref(), Some(PATH));
        if call.member.as_deref() == Some("Claim") {
            assert_eq!(call.body, [Value::Str(String::new())]);
        }
        if call.member.as_deref() == Some("EnrollStart") {
            assert_eq!(call.body, [Value::Str("right-index-finger".into())]);
        }
    }
}
fn enroll(facts: &Arc<Mutex<Facts>>) -> Result<Snapshot, Failure> {
    run_fixture(
        Arc::clone(facts),
        Operation::Enroll {
            target: target(1),
            finger: Finger::RightIndex,
            revision: 2,
        },
        Arc::new(AtomicBool::new(false)),
    )
    .0
}
#[test]
fn enrollment_is_refused_without_claiming_while_several_readers_are_connected() {
    let facts = Arc::new(Mutex::new(Facts {
        readers: vec![PATH.into(), "/net/reactivated/Fprint/Device/1".into()],
        ..Facts::default()
    }));
    assert_eq!(enroll(&facts), Err(Failure::SeveralReaders));
    let facts = facts.lock().unwrap();
    assert_eq!(device_calls(&facts), ["ListEnrolledFingers"]);
    assert_eq!(facts.enrolled, [Finger::LeftThumb]);
}
#[test]
fn enrollment_is_refused_without_claiming_when_the_only_reader_is_another() {
    let facts = Arc::new(Mutex::new(Facts {
        readers: vec!["/net/reactivated/Fprint/Device/1".into()],
        ..Facts::default()
    }));
    assert_eq!(enroll(&facts), Err(Failure::ReaderChanged));
    let facts = facts.lock().unwrap();
    assert_eq!(device_calls(&facts), ["ListEnrolledFingers"]);
    assert_eq!(facts.enrolled, [Finger::LeftThumb]);
}
#[test]
fn refresh_and_delete_keep_working_with_several_readers_connected() {
    let readers = vec![PATH.to_owned(), "/net/reactivated/Fprint/Device/1".into()];
    let facts = Arc::new(Mutex::new(Facts {
        readers: readers.clone(),
        ..Facts::default()
    }));
    let (read, _) = run_fixture(
        Arc::clone(&facts),
        Operation::Refresh { revision: 1 },
        Arc::new(AtomicBool::new(false)),
    );
    assert_eq!(read.unwrap().enrolled, [Finger::LeftThumb]);
    let facts = Arc::new(Mutex::new(Facts {
        readers,
        enrolled: vec![Finger::LeftThumb, Finger::RightIndex],
        ..Facts::default()
    }));
    let (deleted, _) = run_fixture(
        Arc::clone(&facts),
        Operation::Delete {
            target: target(1),
            finger: Finger::RightIndex,
            revision: 2,
        },
        Arc::new(AtomicBool::new(false)),
    );
    assert_eq!(deleted.unwrap().enrolled, [Finger::LeftThumb]);
    assert!(!facts
        .lock()
        .unwrap()
        .calls
        .iter()
        .any(|call| call.member.as_deref() == Some("GetDevices")));
}
#[test]
fn deliberate_delete_removes_only_the_selected_enrolled_finger_and_reports_refusal() {
    for refused in [false, true] {
        let facts = Arc::new(Mutex::new(Facts {
            enrolled: vec![Finger::LeftThumb, Finger::RightIndex],
            behavior: if refused {
                Behavior::DeleteRefused
            } else {
                Behavior::Normal
            },
            ..Facts::default()
        }));
        let (result, _) = run_fixture(
            Arc::clone(&facts),
            Operation::Delete {
                target: target(1),
                finger: Finger::RightIndex,
                revision: 2,
            },
            Arc::new(AtomicBool::new(false)),
        );
        if refused {
            assert_eq!(
                result,
                Err(Failure::Provider(
                    "net.reactivated.Fprint.Error.PrintsNotDeleted".into()
                ))
            );
        } else {
            assert_eq!(result.unwrap().enrolled, [Finger::LeftThumb]);
        }
        let facts = facts.lock().unwrap();
        assert!(!facts.calls.iter().any(|call| matches!(
            call.member.as_deref(),
            Some("DeleteEnrolledFingers" | "DeleteEnrolledFingers2" | "EnrollStart")
        )));
        let deletion = facts
            .calls
            .iter()
            .find(|call| call.member.as_deref() == Some("DeleteEnrolledFinger"))
            .unwrap();
        assert_eq!(deletion.body, [Value::Str("right-index-finger".into())]);
        assert_eq!(device_calls(&facts).last(), Some(&"Release"));
    }
}
#[test]
fn cancellation_lock_owner_loss_and_disconnect_retire_only_the_retained_claim() {
    for (behavior, expected, clean) in [
        (Behavior::Cancel, Failure::Cancelled, true),
        (Behavior::Lock, Failure::Locked, true),
        (Behavior::OwnerLoss, Failure::OwnerLost, false),
        (Behavior::Disconnected, Failure::Disconnected, false),
        (Behavior::Malformed, Failure::InvalidReply, true),
    ] {
        let facts = Arc::new(Mutex::new(Facts {
            behavior,
            ..Facts::default()
        }));
        let (result, _) = run_fixture(
            Arc::clone(&facts),
            Operation::Enroll {
                target: target(1),
                finger: Finger::RightIndex,
                revision: 2,
            },
            Arc::new(AtomicBool::new(false)),
        );
        assert_eq!(result, Err(expected));
        let facts = facts.lock().unwrap();
        let calls = device_calls(&facts);
        assert_eq!(calls.contains(&"EnrollStop"), clean);
        assert_eq!(calls.contains(&"Release"), clean);
        assert_eq!(facts.closed, 1);
        assert!(facts
            .calls
            .iter()
            .filter(|call| call.interface.as_deref() == Some(DEVICE))
            .all(|call| call.destination.as_deref() == Some(OWNER)));
    }
}
#[test]
fn missing_reader_denial_and_stale_account_owner_or_default_path_never_start_enrollment() {
    for scenario in 0..8 {
        let mut initial = Facts::default();
        let expected = match scenario {
            0 => {
                initial.behavior = Behavior::NoReader;
                Failure::NoReader
            }
            1 => {
                initial.behavior = Behavior::Denied;
                Failure::PermissionDenied
            }
            2 => {
                initial.uid = 1001;
                Failure::AccountChanged
            }
            3 => {
                initial.owner = ":1.43".into();
                Failure::OwnerLost
            }
            4 => {
                initial.path = "/net/reactivated/Fprint/Device/1".into();
                Failure::ReaderChanged
            }
            5 => {
                initial.locked = true;
                Failure::Locked
            }
            6 => {
                initial.behavior = Behavior::Missing;
                Failure::ServiceUnavailable
            }
            _ => {
                initial.behavior = Behavior::Unsupported;
                Failure::Unsupported
            }
        };
        let facts = Arc::new(Mutex::new(initial));
        let operation = if scenario == 6 {
            Operation::Refresh { revision: 2 }
        } else {
            Operation::Enroll {
                target: target(1),
                finger: Finger::RightIndex,
                revision: 2,
            }
        };
        let (result, _) = run_fixture(
            Arc::clone(&facts),
            operation,
            Arc::new(AtomicBool::new(false)),
        );
        assert_eq!(result, Err(expected));
        let facts = facts.lock().unwrap();
        assert!(!device_calls(&facts).contains(&"EnrollStart"));
        if scenario != 1 {
            assert!(!device_calls(&facts).contains(&"Claim"));
        }
    }
}

#[test]
fn cancellation_during_claim_and_lock_during_release_never_publish_a_ready_snapshot() {
    for (behavior, expected) in [
        (Behavior::CancelClaim, Failure::Cancelled),
        (Behavior::LockOnRelease, Failure::Locked),
    ] {
        let facts = Arc::new(Mutex::new(Facts {
            behavior,
            ..Facts::default()
        }));
        let operation = if matches!(behavior, Behavior::CancelClaim) {
            Operation::Enroll {
                target: target(1),
                finger: Finger::RightIndex,
                revision: 2,
            }
        } else {
            Operation::Delete {
                target: target(1),
                finger: Finger::LeftThumb,
                revision: 2,
            }
        };
        let (result, _) = run_fixture(
            Arc::clone(&facts),
            operation,
            Arc::new(AtomicBool::new(false)),
        );
        assert_eq!(result, Err(expected));
        let facts = facts.lock().unwrap();
        let calls = device_calls(&facts);
        assert!(calls.contains(&"Release"));
        assert!(!calls.contains(&"EnrollStart"));
        assert!(!calls.contains(&"EnrollStop"));
    }
}

struct ManualTask {
    operation: Operation,
    finished: bool,
    joined: usize,
    cancelled: Arc<AtomicBool>,
    progress: SharedProgress,
    result: Option<Result<Snapshot, Failure>>,
    cancelled_at_join: bool,
}
struct ManualJob(Arc<Mutex<ManualTask>>);
impl Job for ManualJob {
    fn is_finished(&self) -> bool {
        self.0.lock().unwrap().finished
    }
    fn join(self: Box<Self>) -> Result<Snapshot, Failure> {
        let mut task = self.0.lock().unwrap();
        task.joined += 1;
        task.cancelled_at_join = task.cancelled.load(Ordering::Acquire);
        task.result.take().unwrap_or(Err(Failure::Cancelled))
    }
}
type ManualTasks = Arc<Mutex<Vec<Arc<Mutex<ManualTask>>>>>;
fn controlled() -> (Controller, ManualTasks) {
    let tasks = Arc::new(Mutex::new(Vec::new()));
    let held = Arc::clone(&tasks);
    let controller = Controller::with_start(Box::new(move |operation, cancelled, progress| {
        let task = Arc::new(Mutex::new(ManualTask {
            operation,
            cancelled,
            progress,
            finished: false,
            joined: 0,
            result: None,
            cancelled_at_join: false,
        }));
        held.lock().unwrap().push(Arc::clone(&task));
        Ok(Box::new(ManualJob(task)))
    }));
    (controller, tasks)
}
fn finish(task: &Arc<Mutex<ManualTask>>) {
    let mut task = task.lock().unwrap();
    task.result = Some(Ok(snapshot(task.operation.revision())));
    task.finished = true;
}
fn ready() -> (Controller, ManualTasks) {
    let (mut controller, tasks) = controlled();
    assert!(controller.refresh());
    finish(&tasks.lock().unwrap()[0]);
    assert!(controller.poll());
    (controller, tasks)
}
#[test]
fn controller_is_send_lazy_and_retains_one_worker_until_finished_with_no_idle_timer() {
    fn sendable<T: Send>() {}
    sendable::<Controller>();
    let (mut controller, tasks) = controlled();
    assert!(controller.is_idle());
    assert_eq!(controller.wait(), None);
    assert_eq!(controller.view().phase, Phase::Dormant);
    assert!(tasks.lock().unwrap().is_empty());
    assert!(controller.refresh());
    assert!(!controller.refresh());
    assert_eq!(controller.wait(), Some(Duration::from_millis(50)));
    let task = Arc::clone(&tasks.lock().unwrap()[0]);
    assert!(!controller.poll());
    assert_eq!(task.lock().unwrap().joined, 0);
    finish(&task);
    assert!(controller.poll());
    assert_eq!(controller.view().phase, Phase::Ready);
    assert!(controller.is_idle());
    assert_eq!(controller.wait(), None);
    assert_eq!(task.lock().unwrap().joined, 1);
    controller.set_locked(false);
    assert_eq!(
        controller.view().phase,
        Phase::Ready,
        "repeated unlocked facts preserve the fresh view"
    );
}
#[test]
fn controller_refuses_stale_selection_and_preserves_only_coalesced_current_progress() {
    let (mut controller, tasks) = ready();
    let old = controller.view().snapshot.as_ref().unwrap().target.clone();
    assert!(controller.refresh());
    finish(&tasks.lock().unwrap()[1]);
    controller.poll();
    assert!(!controller.enroll(&old, Finger::RightIndex));
    assert_eq!(controller.view().failure, Some(Failure::StaleSelection));
    assert_eq!(tasks.lock().unwrap().len(), 2);
    assert!(controller.refresh());
    finish(&tasks.lock().unwrap()[2]);
    controller.poll();
    let target = controller.view().snapshot.as_ref().unwrap().target.clone();
    assert!(controller.enroll(&target, Finger::RightIndex));
    controller.set_locked(false);
    assert_eq!(
        controller.view().phase,
        Phase::Enrolling {
            finger: Finger::RightIndex
        }
    );
    assert_eq!(controller.view().snapshot.as_ref().unwrap().target, target);
    let task = Arc::clone(&tasks.lock().unwrap()[3]);
    for stages_passed in [1, 2] {
        *task.lock().unwrap().progress.lock().unwrap() = Some(Progress {
            status: EnrollStatus::StagePassed,
            stages_passed,
            stages_total: Some(2),
        });
    }
    assert!(controller.poll());
    assert_eq!(
        controller.view().progress.as_ref().unwrap().stages_passed,
        2
    );
    controller.cancel();
    assert!(!controller.refresh());
    assert!(!controller.poll());
    assert!(!controller.is_idle());
    finish(&task);
    assert!(controller.poll());
    assert_eq!(controller.view().phase, Phase::Ready);
    assert_eq!(
        controller.view().snapshot,
        Some(snapshot(4)),
        "what finished before it could be stopped is what there is now"
    );
    assert_eq!(controller.view().failure, Some(Failure::Cancelled));
}

fn finish_with(task: &Arc<Mutex<ManualTask>>, failure: Failure) {
    let mut task = task.lock().unwrap();
    task.result = Some(Err(failure));
    task.finished = true;
}

#[test]
fn a_failed_attempt_keeps_the_fingers_and_can_be_repeated_at_once() {
    for failure in [
        Failure::EnrollFailed,
        Failure::Duplicate,
        Failure::StorageFull,
        Failure::StaleSelection,
        Failure::PermissionDenied,
        Failure::Busy,
    ] {
        let (mut controller, tasks) = ready();
        let read = controller.view().snapshot.clone().unwrap();
        assert!(controller.enroll(&read.target, Finger::RightIndex));
        finish_with(&tasks.lock().unwrap()[1], failure.clone());
        assert!(controller.poll());
        assert_eq!(controller.view().phase, Phase::Ready, "{failure:?}");
        assert_eq!(controller.view().failure, Some(failure));
        assert_eq!(controller.view().snapshot.as_ref(), Some(&read));
        assert!(controller.enroll(&read.target, Finger::RightMiddle));
        assert_eq!(controller.view().failure, None);
    }
}

#[test]
fn losing_the_reader_or_the_session_forgets_the_fingers() {
    for failure in [
        Failure::Transport,
        Failure::NoReader,
        Failure::ServiceUnavailable,
        Failure::Disconnected,
        Failure::Locked,
    ] {
        for cancelled in [false, true] {
            let (mut controller, tasks) = ready();
            let target = controller.view().snapshot.as_ref().unwrap().target.clone();
            assert!(controller.enroll(&target, Finger::RightIndex));
            if cancelled {
                controller.cancel();
            }
            finish_with(&tasks.lock().unwrap()[1], failure.clone());
            assert!(controller.poll());
            assert!(controller.view().snapshot.is_none(), "{failure:?}");
            assert_eq!(
                controller.view().phase,
                if failure == Failure::Locked {
                    Phase::Locked
                } else {
                    Phase::Unavailable
                }
            );
            assert_eq!(controller.view().failure, Some(failure.clone()));
        }
    }
}

#[test]
fn a_cancelled_look_returns_to_what_was_read_before_it() {
    let (mut controller, tasks) = ready();
    let read = controller.view().snapshot.clone();
    assert!(controller.refresh());
    controller.cancel();
    finish_with(&tasks.lock().unwrap()[1], Failure::Cancelled);
    assert!(controller.poll());
    assert_eq!(controller.view().phase, Phase::Ready);
    assert_eq!(controller.view().snapshot, read);

    let (mut controller, tasks) = controlled();
    assert!(controller.refresh());
    controller.cancel();
    finish_with(&tasks.lock().unwrap()[0], Failure::Cancelled);
    assert!(controller.poll());
    assert_eq!(controller.view().phase, Phase::Dormant);
}

#[test]
fn the_page_keeps_its_badges_and_buttons_after_a_failed_or_cancelled_enrolment() {
    use crate::pages::fingerprints_form::Fingerprints;
    use seeddesk_control_ui::Model as _;
    use seeddesk_settings_ui::test_support::form_helpers::{press, require_row as row};

    let (controller, tasks) = controlled();
    let mut page = Fingerprints::with(controller);
    page.refresh();
    finish(&tasks.lock().unwrap()[0]);
    page.refresh();
    press(&mut page, "finger:right-index-finger");
    let enroll = |page: &mut Fingerprints| {
        let action = row(&page.view(), "enroll").action_id.clone().unwrap();
        press(page, &action);
    };
    for (attempt, failure) in [(1, Failure::EnrollFailed), (2, Failure::Cancelled)] {
        enroll(&mut page);
        assert!(!row(&page.view(), "enroll").enabled);
        if failure == Failure::Cancelled {
            press(&mut page, "cancel");
        }
        finish_with(&tasks.lock().unwrap()[attempt], failure.clone());
        page.refresh();
        let view = page.view();
        assert_eq!(view.notice.is_some(), failure != Failure::Cancelled);
        assert_eq!(
            view.rows.iter().any(|row| row.id == "progress:count"),
            failure == Failure::Cancelled
        );
        assert_eq!(
            row(&view, "reader:name").label,
            "Fixture reader: press a finger on it"
        );
        assert_eq!(
            row(&view, "finger:left-thumb").label,
            "Left thumb, enrolled"
        );
        assert!(row(&view, "enroll").enabled);
    }
}
#[test]
fn controller_cancel_lock_close_and_teardown_fence_late_answers_and_join_owned_work() {
    for boundary in 0..4 {
        let (mut controller, tasks) = ready();
        let target = controller.view().snapshot.as_ref().unwrap().target.clone();
        assert!(controller.delete(&target, Finger::LeftThumb));
        let task = Arc::clone(&tasks.lock().unwrap()[1]);
        *task.lock().unwrap().progress.lock().unwrap() = Some(Progress {
            status: EnrollStatus::Started,
            stages_passed: 0,
            stages_total: None,
        });
        assert!(controller.poll());
        match boundary {
            0 => controller.cancel(),
            1 => controller.set_locked(true),
            _ => controller.close(),
        }
        assert!(task.lock().unwrap().cancelled.load(Ordering::Acquire));
        assert!(!controller.is_idle());
        assert!(controller.view().progress.is_none());
        if boundary >= 1 {
            controller.cancel();
            assert_eq!(
                controller.view().phase,
                if boundary == 1 {
                    Phase::Locked
                } else {
                    Phase::Closed
                },
                "a repeated cancel cannot reopen a locked or closed controller"
            );
        }
        if boundary == 3 {
            drop(controller);
            assert_eq!(task.lock().unwrap().joined, 1);
            assert!(task.lock().unwrap().cancelled_at_join);
            continue;
        }
        assert!(!controller.poll());
        assert_eq!(task.lock().unwrap().joined, 0);
        finish(&task);
        assert!(controller.poll());
        assert_eq!(task.lock().unwrap().joined, 1);
        assert_eq!(controller.view().snapshot.is_some(), boundary == 0);
        assert_eq!(
            controller.view().phase,
            match boundary {
                0 => Phase::Ready,
                1 => Phase::Locked,
                _ => Phase::Closed,
            }
        );
        if boundary == 1 {
            controller.set_locked(false);
            assert_eq!(controller.view().phase, Phase::Dormant);
        }
        if boundary == 2 {
            assert!(!controller.refresh());
        }
    }
}
